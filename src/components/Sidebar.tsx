import React, { useState } from 'react';
import {
  AlertCircle,
  ArrowUpCircle,
  ArrowUpFromLine,
  AudioWaveform,
  Award,
  CalendarClock,
  CheckCircle2,
  Cloud,
  Compass,
  Disc,
  Disc3,
  Download,
  Library,
  Loader2,
  RefreshCw,
  Search,
  SlidersHorizontal,
  Smartphone,
  UserCheck,
  UserX,
  Wifi,
} from 'lucide-react';
import type { CatalogSection } from '../types/ipc';
import { formatBytes, formatSpeed, getVipBadgeLabel } from '../api/tauri';
import { useAppStore } from '../store/useAppStore';

interface NavCatalogItem {
  section: CatalogSection;
  label: string;
  icon: React.ComponentType<{ className?: string }>;
}

const CATALOG_NAV: NavCatalogItem[] = [
  { section: 'Home', label: '首页推荐', icon: Compass },
  { section: 'Hires', label: 'Hi-Res 专辑库', icon: Disc3 },
  { section: 'Class', label: 'DSD & WAV', icon: AudioWaveform },
  { section: 'Chanpai', label: '发烧厂牌', icon: Award },
  { section: 'Latest', label: '更新日志', icon: CalendarClock },
];

const ACTIVE_STAGES = new Set([
  'Queued',
  'Parsing',
  'Transferring',
  'FetchingLink',
  'Downloading',
  'Verifying',
  'Extracting',
  'Importing',
  'Cleaning',
]);

const ATTENTION_STAGES = new Set(['NeedPassword', 'NeedBaiduLogin', 'Failed']);

function formatCompactVersion(rawVersion?: string | null): string {
  const cleaned = (rawVersion ?? '').trim().replace(/^[vV]/, '');
  if (!cleaned) return 'v15.0';
  const parts = cleaned.split('.');
  if (parts.length >= 3 && parts[2] === '0') {
    return `v${parts[0]}.${parts[1]}`;
  }
  return `v${cleaned}`;
}

export const Sidebar: React.FC = () => {
  const activeWorkspace = useAppStore((s) => s.activeWorkspace);
  const activeSection = useAppStore((s) => s.activeSection);
  const unreadNewReleases = useAppStore((s) => s.unreadNewReleases);
  const tasks = useAppStore((s) => s.tasks);
  const localAlbums = useAppStore((s) => s.localAlbums);
  const localScanning = useAppStore((s) => s.localScanning);
  const libraryScanProgress = useAppStore((s) => s.libraryScanProgress);
  const updateInfo = useAppStore((s) => s.updateInfo);
  const updateProgress = useAppStore((s) => s.updateProgress);
  const updateBusy = useAppStore((s) => s.updateBusy);
  const dapSnapshot = useAppStore((s) => s.dapSnapshot);
  const dapScanning = useAppStore((s) => s.dapScanning);
  const dapSyncProgress = useAppStore((s) => s.dapSyncProgress);
  const dapEnrichProgress = useAppStore((s) => s.dapEnrichProgress);
  const opticalSnapshot = useAppStore((s) => s.opticalSnapshot);
  const opticalRipRunning = useAppStore((s) => Boolean(s.opticalRipProgress?.running));
  const opticalRipPct = useAppStore((s) =>
    s.opticalRipProgress?.running
      ? Math.min(100, Math.max(0, Math.round(s.opticalRipProgress.progress)))
      : 0,
  );
  const siteAuth = useAppStore((s) => s.siteAuth);
  const baiduAuth = useAppStore((s) => s.baiduAuth);
  const navigateCatalogSection = useAppStore((s) => s.navigateCatalogSection);
  const setWorkspace = useAppStore((s) => s.setWorkspace);
  const setLoginModalOpen = useAppStore((s) => s.setLoginModalOpen);
  const setBaiduWizardModalOpen = useAppStore((s) => s.setBaiduWizardModalOpen);
  const setCommandPaletteOpen = useAppStore((s) => s.setCommandPaletteOpen);
  const runOneClickUpdate = useAppStore((s) => s.runOneClickUpdate);
  const ejectOpticalDisc = useAppStore((s) => s.ejectOpticalDisc);

  const [ejectBusy, setEjectBusy] = useState(false);

  const activeTasks = tasks.filter((t) => ACTIVE_STAGES.has(t.stage));
  const attentionCount = tasks.filter((t) => ATTENTION_STAGES.has(t.stage)).length;
  const avgProgress =
    activeTasks.length > 0
      ? Math.round(
          activeTasks.reduce((sum, t) => sum + Math.max(0, Math.min(100, t.progress)), 0) /
            activeTasks.length,
        )
      : 0;

  const baiduReady = baiduAuth.configured && baiduAuth.oauthConnected && baiduAuth.webSessionReady;
  const baiduPartial = baiduAuth.configured && (baiduAuth.oauthConnected || baiduAuth.webSessionReady);
  const vipInfo = getVipBadgeLabel(baiduAuth.vipType);

  const dapDevice = dapSnapshot.device;
  const dapConnected = Boolean(dapDevice && dapDevice.connected);
  const dapDiag = dapSnapshot.usbDiagnostic ?? null;
  const dapSyncing = Boolean(
    dapSyncProgress &&
      dapSyncProgress.stage !== 'Completed' &&
      dapSyncProgress.stage !== 'Failed',
  );
  const dapEnriching = Boolean(dapEnrichProgress?.running || dapSnapshot.enriching);
  const dapEnrichDone = dapEnrichProgress?.done ?? dapSnapshot.enrichDone ?? 0;
  const dapEnrichTotal = dapEnrichProgress?.total ?? dapSnapshot.enrichTotal ?? 0;
  const dapEnrichPct =
    dapEnrichTotal > 0
      ? Math.min(100, Math.max(6, Math.round((dapEnrichDone / dapEnrichTotal) * 100)))
      : 0;
  const dapFreeBytes = dapDevice
    ? dapDevice.storages.reduce((sum, st) => sum + (st.freeBytes || 0), 0)
    : 0;
  const dapSyncPct = dapSyncProgress
    ? Math.min(100, Math.max(0, Math.round(dapSyncProgress.progress)))
    : 0;
  const showDapTransportCard =
    dapConnected || dapScanning || dapSyncing || dapEnriching || Boolean(dapDiag);

  const opticalState = opticalSnapshot?.state ?? 'noDrive';
  const opticalDrives = opticalSnapshot?.drives ?? [];
  const hasOpticalDrive = opticalDrives.length > 0;
  const activeOpticalDrive =
    opticalDrives.find((d) => d.driveLetter === opticalSnapshot?.activeDrive) ??
    opticalDrives[0] ??
    null;
  const opticalDriveLetter =
    opticalSnapshot?.activeDrive || activeOpticalDrive?.driveLetter || '';
  const opticalDiscLoaded = opticalState === 'audioCd' || opticalState === 'dataDisc';
  const cleanDriveModel =
    (activeOpticalDrive?.friendlyName || '')
      .replace(/\s*\([A-Za-z]:\)\s*$/, '')
      .trim() ||
    [activeOpticalDrive?.vendor, activeOpticalDrive?.product]
      .filter(Boolean)
      .join(' ')
      .trim() ||
    '外置光驱';
  const opticalPrimaryLabel = opticalDiscLoaded
    ? opticalSnapshot?.albumTitle?.trim() || cleanDriveModel
    : cleanDriveModel;
  const opticalTagLabel =
    opticalState === 'audioCd'
      ? 'CD-DA'
      : opticalState === 'dataDisc'
        ? 'Hi-Res'
        : opticalState === 'loading'
          ? '识别中'
          : opticalState === 'error'
            ? opticalDriveLetter
              ? `异常 ${opticalDriveLetter}`
              : '异常'
            : opticalDriveLetter
              ? `空仓 ${opticalDriveLetter}`
              : '空仓';
  const canEjectOptical =
    hasOpticalDrive && !ejectBusy && opticalState !== 'loading';

  const handleEjectOptical = async (e: React.MouseEvent<HTMLButtonElement>) => {
    e.stopPropagation();
    if (!canEjectOptical) return;
    setEjectBusy(true);
    try {
      await ejectOpticalDisc(opticalDriveLetter || undefined);
    } finally {
      setEjectBusy(false);
    }
  };

  const isLibScanning = localScanning || Boolean(libraryScanProgress?.running);
  const libScanPct = libraryScanProgress
    ? Math.min(100, Math.max(0, Math.round(libraryScanProgress.progress)))
    : 0;
  const isLibDiscovering = !libraryScanProgress || libraryScanProgress.stage === 'discovering';

  const versionBadge = formatCompactVersion(updateInfo?.currentVersion);
  const hasAvailableUpdate = Boolean(updateInfo?.hasUpdate);
  const showUpdatePill = updateBusy || hasAvailableUpdate;
  const showUpdateBar = Boolean(
    updateProgress &&
      ['downloading', 'verifying', 'applying', 'restarting'].includes(updateProgress.stage),
  );
  const updatePct = updateProgress
    ? Math.min(100, Math.max(0, Math.round(updateProgress.progress)))
    : 0;
  const updatePillLabel = updateBusy
    ? updateProgress?.stage === 'downloading'
      ? `更新中 ${updatePct}%`
      : updateProgress?.stage === 'verifying'
        ? '校验中'
        : updateProgress?.stage === 'applying' || updateProgress?.stage === 'restarting'
          ? '升级中'
          : '检查中'
    : '新版本';

  return (
    <aside className="w-[236px] shrink-0 h-full bg-[#121419] border-r border-white/[0.07] flex flex-col select-none">
      {/* Minimal Brand Header + GitHub Updater */}
      <div className="px-3 py-3 border-b border-white/[0.07] space-y-2">
        <div className="flex items-center justify-between gap-1">
          <div className="flex items-center gap-2 shrink-0">
            <div className="w-7 h-7 rounded-lg bg-[#161920] border border-white/[0.09] flex items-center justify-center shrink-0">
              <AudioWaveform className="w-3.5 h-3.5 text-[#D4A853]" />
            </div>
            <div className="flex items-baseline gap-1.5 shrink-0">
              <h1 className="text-[15px] font-semibold tracking-tight text-[#ECEEF2] whitespace-nowrap shrink-0 leading-none">
                HiResDesk
              </h1>
              <span className="text-[11px] font-mono tabular-nums text-[#636978] whitespace-nowrap shrink-0 leading-none">
                {versionBadge}
              </span>
            </div>
          </div>

          <button
            type="button"
            disabled={updateBusy}
            onClick={() => void runOneClickUpdate()}
            aria-label={hasAvailableUpdate ? '下载并更新版本' : '检查更新'}
            title={
              hasAvailableUpdate
                ? `发现新版本 v${updateInfo?.latestVersion}，点击下载并更新`
                : '检查更新'
            }
            className={`group relative h-7 rounded-lg border inline-flex items-center justify-center shrink-0 transition-colors disabled:opacity-75 ${
              showUpdatePill
                ? 'px-1.5 gap-1 bg-[#D4A853]/15 hover:bg-[#D4A853]/25 border-[#D4A853]/40 text-[#D4A853] text-[11px] font-medium'
                : 'w-7 bg-[#161920] hover:bg-[#1C2029] border-white/[0.08] hover:border-[#D4A853]/35 text-[#9BA1AE] hover:text-[#D4A853]'
            }`}
          >
            {updateBusy ? (
              <Loader2 className="w-3 h-3 animate-spin text-[#D4A853] shrink-0" />
            ) : hasAvailableUpdate ? (
              <ArrowUpCircle className="w-3 h-3 text-[#D4A853] shrink-0" />
            ) : (
              <RefreshCw className="w-3.5 h-3.5 shrink-0 transition-transform duration-200 group-hover:rotate-45" />
            )}
            {showUpdatePill && (
              <span className="font-mono tabular-nums whitespace-nowrap">
                {updatePillLabel}
              </span>
            )}
          </button>
        </div>

        {showUpdateBar && updateProgress && (
          <div className="space-y-1 pt-0.5">
            <div className="flex items-center justify-between gap-2 text-[11px] font-mono tabular-nums text-[#9BA1AE]">
              <span title={updateProgress.message} className="truncate">
                {updateProgress.message}
              </span>
              <span className="text-[#D4A853] shrink-0">
                {updateProgress.stage === 'downloading' && updateProgress.speedBytesPerSec > 0
                  ? `${formatSpeed(updateProgress.speedBytesPerSec)} · ${updatePct}%`
                  : `${updatePct}%`}
              </span>
            </div>
            <div className="w-full h-1 rounded-full bg-white/[0.08] overflow-hidden">
              <div
                className="h-full bg-[#D4A853] transition-all duration-200"
                style={{ width: `${Math.max(4, updatePct)}%` }}
              />
            </div>
          </div>
        )}

        <button
          type="button"
          onClick={() => setCommandPaletteOpen(true)}
          title="全局搜索与命令面板 (Ctrl+K)"
          className="w-full flex items-center justify-between gap-2 px-2.5 py-1.5 rounded-lg bg-[#0C0D10]/70 hover:bg-[#161920] border border-white/[0.07] hover:border-white/[0.12] text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors"
        >
          <span className="inline-flex items-center gap-2 min-w-0">
            <Search className="w-3.5 h-3.5 text-[#636978] shrink-0" />
            <span className="text-[12px] truncate">搜索</span>
          </span>
          <kbd className="px-1.5 py-[1px] rounded bg-[#161920] border border-white/[0.08] font-mono text-[11px] text-[#636978] shrink-0">
            Ctrl K
          </kbd>
        </button>
      </div>

      {/* Scrollable Navigation */}
      <nav className="flex-1 overflow-y-auto px-2.5 py-3 space-y-4">
        {/* Online Catalog Section */}
        <div>
          <div className="px-2.5 mb-1.5">
            <span className="text-[11px] font-medium tracking-wider text-[#636978]">
              在线目录
            </span>
          </div>
          <ul className="space-y-0.5">
            {CATALOG_NAV.map((item) => {
              const Icon = item.icon;
              const isActive =
                activeWorkspace === 'catalog' && activeSection === item.section;
              const showUnread = item.section === 'Latest' && unreadNewReleases > 0;
              return (
                <li key={item.section}>
                  <button
                    type="button"
                    onClick={() => void navigateCatalogSection(item.section)}
                    className={`group relative w-full flex items-center gap-2.5 px-2.5 py-2 rounded-lg text-[13px] font-medium transition-colors duration-150 ${
                      isActive
                        ? 'bg-[#D4A853]/12 text-[#ECEEF2]'
                        : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.04]'
                    }`}
                  >
                    {isActive && (
                      <span className="absolute left-0 top-1.5 bottom-1.5 w-[2.5px] rounded-r-full bg-[#D4A853]" />
                    )}
                    <Icon
                      className={`w-4 h-4 shrink-0 transition-colors ${
                        isActive
                          ? 'text-[#D4A853]'
                          : 'text-[#636978] group-hover:text-[#9BA1AE]'
                      }`}
                    />
                    <span className="truncate flex-1 text-left">{item.label}</span>
                    {showUnread && (
                      <span className="px-1.5 py-0.5 min-w-[20px] text-center rounded-full text-[11px] font-mono font-semibold tabular-nums bg-[#D4A853] text-[#111215]">
                        {unreadNewReleases > 99 ? '99+' : unreadNewReleases}
                      </span>
                    )}
                  </button>
                </li>
              );
            })}
          </ul>
        </div>

        {/* Local Section */}
        <div>
          <div className="px-2.5 mb-1.5">
            <span className="text-[11px] font-medium tracking-wider text-[#636978]">
              本地
            </span>
          </div>
          <ul className="space-y-0.5">
            {/* Downloads & Extraction */}
            <li>
              <button
                type="button"
                onClick={() => setWorkspace('downloads')}
                className={`group relative w-full flex flex-col px-2.5 py-2 rounded-lg text-[13px] font-medium transition-colors duration-150 ${
                  activeWorkspace === 'downloads'
                    ? 'bg-[#D4A853]/12 text-[#ECEEF2]'
                    : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.04]'
                }`}
              >
                {activeWorkspace === 'downloads' && (
                  <span className="absolute left-0 top-1.5 bottom-1.5 w-[2.5px] rounded-r-full bg-[#D4A853]" />
                )}
                <div className="flex items-center gap-2.5 w-full">
                  <Download
                    className={`w-4 h-4 shrink-0 transition-colors ${
                      activeWorkspace === 'downloads'
                        ? 'text-[#D4A853]'
                        : 'text-[#636978] group-hover:text-[#9BA1AE]'
                    }`}
                  />
                  <span className="truncate flex-1 text-left">下载与解压</span>
                  {attentionCount > 0 && (
                    <span
                      title="有任务需要处理"
                      className="text-[11px] font-mono font-medium tabular-nums text-amber-300"
                    >
                      !{attentionCount}
                    </span>
                  )}
                  {activeTasks.length > 0 && (
                    <span className="text-[11px] font-mono tabular-nums text-[#D4A853]">
                      {activeTasks.length}
                    </span>
                  )}
                </div>
                {activeTasks.length > 0 && (
                  <div className="mt-2 w-full flex items-center gap-2 pl-6">
                    <div className="flex-1 h-1 rounded-full bg-white/[0.08] overflow-hidden">
                      <div
                        className="h-full bg-[#D4A853] transition-all duration-300"
                        style={{ width: `${Math.max(6, avgProgress)}%` }}
                      />
                    </div>
                    <span className="text-[11px] font-mono tabular-nums text-[#D4A853]">
                      {avgProgress}%
                    </span>
                  </div>
                )}
              </button>
            </li>

            {/* Local Library */}
            <li>
              <button
                type="button"
                onClick={() => setWorkspace('library')}
                className={`group relative w-full flex flex-col px-2.5 py-2 rounded-lg text-[13px] font-medium transition-colors duration-150 ${
                  activeWorkspace === 'library'
                    ? 'bg-[#D4A853]/12 text-[#ECEEF2]'
                    : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.04]'
                }`}
              >
                {activeWorkspace === 'library' && (
                  <span className="absolute left-0 top-1.5 bottom-1.5 w-[2.5px] rounded-r-full bg-[#D4A853]" />
                )}
                <div className="flex items-center gap-2.5 w-full">
                  <Library
                    className={`w-4 h-4 shrink-0 transition-colors ${
                      activeWorkspace === 'library'
                        ? 'text-[#D4A853]'
                        : 'text-[#636978] group-hover:text-[#9BA1AE]'
                    }`}
                  />
                  <span className="truncate flex-1 text-left">本地曲库</span>
                  {isLibScanning ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                  ) : localAlbums.length > 0 ? (
                    <span className="text-[11px] font-mono tabular-nums text-[#636978]">
                      {localAlbums.length}
                    </span>
                  ) : null}
                </div>
                {isLibScanning && (
                  <div className="mt-2 w-full flex items-center gap-2 pl-6">
                    <div className="flex-1 h-1 rounded-full bg-white/[0.08] overflow-hidden">
                      <div
                        className={`h-full bg-[#D4A853] transition-all duration-200 ${
                          isLibDiscovering ? 'animate-pulse' : ''
                        }`}
                        style={{ width: `${isLibDiscovering ? 24 : Math.max(6, libScanPct)}%` }}
                      />
                    </div>
                    <span className="text-[11px] font-mono tabular-nums text-[#D4A853]">
                      {isLibDiscovering ? '...' : `${libScanPct}%`}
                    </span>
                  </div>
                )}
              </button>
            </li>

            {/* Portable Player / DAP Manager */}
            <li>
              <button
                type="button"
                onClick={() => setWorkspace('dap')}
                className={`group relative w-full flex flex-col px-2.5 py-2 rounded-lg text-[13px] font-medium transition-colors duration-150 ${
                  activeWorkspace === 'dap'
                    ? 'bg-[#D4A853]/12 text-[#ECEEF2]'
                    : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.04]'
                }`}
              >
                {activeWorkspace === 'dap' && (
                  <span className="absolute left-0 top-1.5 bottom-1.5 w-[2.5px] rounded-r-full bg-[#D4A853]" />
                )}
                <div className="flex items-center gap-2.5 w-full">
                  <Smartphone
                    className={`w-4 h-4 shrink-0 transition-colors ${
                      activeWorkspace === 'dap'
                        ? 'text-[#D4A853]'
                        : dapDiag
                          ? 'text-amber-400'
                          : dapConnected
                            ? 'text-emerald-400'
                            : 'text-[#636978] group-hover:text-[#9BA1AE]'
                    }`}
                  />
                  <span className="truncate flex-1 text-left">播放器</span>
                  {dapScanning || dapSyncing || dapEnriching ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                  ) : dapDiag ? (
                    <span className="text-[11px] font-medium text-amber-300 shrink-0">
                      {dapDiag.kind === 'mtpLockedOrCharging' ? '待开 MTP' : '待处理'}
                    </span>
                  ) : dapConnected ? (
                    <span className="inline-flex items-center gap-1.5 shrink-0">
                      <span className="w-1.5 h-1.5 rounded-full bg-emerald-400" />
                      <span className="text-[11px] font-mono tabular-nums text-emerald-300">
                        {dapSnapshot.totalAlbums}
                      </span>
                    </span>
                  ) : (
                    <span className="text-[11px] text-[#636978] shrink-0">
                      未连接
                    </span>
                  )}
                </div>
                {dapSyncing && (
                  <div className="mt-2 w-full flex items-center gap-2 pl-6">
                    <div className="flex-1 h-1 rounded-full bg-white/[0.08] overflow-hidden">
                      <div
                        className="h-full bg-[#D4A853] transition-all duration-300"
                        style={{ width: `${Math.max(6, dapSyncPct)}%` }}
                      />
                    </div>
                    <span className="text-[11px] font-mono tabular-nums text-[#D4A853]">
                      {dapSyncPct}%
                    </span>
                  </div>
                )}
              </button>
            </li>

            {/* Physical Optical Drive Transport */}
            <li>
              <button
                type="button"
                onClick={() => setWorkspace('optical')}
                className={`group relative w-full flex flex-col px-2.5 py-2 rounded-lg text-[13px] font-medium transition-colors duration-150 ${
                  activeWorkspace === 'optical'
                    ? 'bg-[#D4A853]/12 text-[#ECEEF2]'
                    : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.04]'
                }`}
              >
                {activeWorkspace === 'optical' && (
                  <span className="absolute left-0 top-1.5 bottom-1.5 w-[2.5px] rounded-r-full bg-[#D4A853]" />
                )}
                <div className="flex items-center gap-2.5 w-full">
                  <Disc
                    className={`w-4 h-4 shrink-0 transition-colors ${
                      activeWorkspace === 'optical'
                        ? 'text-[#D4A853]'
                        : opticalState === 'error'
                          ? 'text-amber-400'
                          : opticalDiscLoaded
                            ? 'text-emerald-400'
                            : 'text-[#636978] group-hover:text-[#9BA1AE]'
                    }`}
                  />
                  <span className="truncate flex-1 text-left">光驱</span>
                  {opticalRipRunning ? (
                    <span className="inline-flex items-center gap-1 shrink-0">
                      <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                      <span className="text-[11px] font-mono tabular-nums text-[#D4A853]">
                        {opticalRipPct}%
                      </span>
                    </span>
                  ) : opticalState === 'loading' ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                  ) : opticalDiscLoaded ? (
                    <span className="inline-flex items-center gap-1.5 shrink-0">
                      <span className="w-1.5 h-1.5 rounded-full bg-emerald-400" />
                      <span className="text-[11px] font-mono tabular-nums text-emerald-300">
                        {opticalSnapshot?.trackCount ?? 0}
                      </span>
                    </span>
                  ) : hasOpticalDrive ? (
                    <span className="text-[11px] font-mono tabular-nums text-[#636978] shrink-0">
                      {opticalDriveLetter}
                    </span>
                  ) : null}
                </div>
              </button>
            </li>

            {/* Account & Settings */}
            <li>
              <button
                type="button"
                onClick={() => setWorkspace('settings')}
                className={`group relative w-full flex items-center gap-2.5 px-2.5 py-2 rounded-lg text-[13px] font-medium transition-colors duration-150 ${
                  activeWorkspace === 'settings'
                    ? 'bg-[#D4A853]/12 text-[#ECEEF2]'
                    : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.04]'
                }`}
              >
                {activeWorkspace === 'settings' && (
                  <span className="absolute left-0 top-1.5 bottom-1.5 w-[2.5px] rounded-r-full bg-[#D4A853]" />
                )}
                <SlidersHorizontal
                  className={`w-4 h-4 shrink-0 transition-colors ${
                    activeWorkspace === 'settings'
                      ? 'text-[#D4A853]'
                      : 'text-[#636978] group-hover:text-[#9BA1AE]'
                  }`}
                />
                <span className="truncate flex-1 text-left">账号与设置</span>
              </button>
            </li>
          </ul>
        </div>
      </nav>

      {/* Compact 2-Tier Studio Status Dock */}
      <div className="p-2 border-t border-white/[0.07] space-y-1.5 bg-[#0C0D10]/50">
        {/* Tier 1: 2-Column Compact Account Pills */}
        <div className="grid grid-cols-2 gap-1.5">
          {/* Left Pill: Site Auth */}
          <button
            type="button"
            onClick={() =>
              siteAuth.loggedIn ? setWorkspace('settings') : setLoginModalOpen(true)
            }
            title={
              siteAuth.loggedIn
                ? `官网已登录 (${siteAuth.phoneMasked || '已认证'}) · 点击打开设置`
                : '官网未登录 · 点击登录账号'
            }
            className="min-w-0 px-2 py-1.5 rounded-lg bg-[#161920] hover:bg-[#1C2029] border border-white/[0.07] hover:border-white/[0.13] transition-colors text-left"
          >
            <div className="flex items-center justify-between gap-1">
              <span className="inline-flex items-center gap-1 min-w-0">
                {siteAuth.loggedIn ? (
                  <UserCheck className="w-3 h-3 text-emerald-400 shrink-0" />
                ) : (
                  <UserX className="w-3 h-3 text-amber-400 shrink-0" />
                )}
                <span className="text-[11px] font-medium text-[#ECEEF2] whitespace-nowrap">
                  官网
                </span>
              </span>
              <span
                className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                  siteAuth.loggedIn ? 'bg-emerald-400' : 'bg-amber-400'
                }`}
              />
            </div>
            <p className="text-[11px] font-mono tabular-nums text-[#636978] truncate mt-0.5 leading-tight">
              {siteAuth.loggedIn ? siteAuth.phoneMasked || '已登录' : '未登录'}
            </p>
          </button>

          {/* Right Pill: Baidu Netdisk */}
          <button
            type="button"
            onClick={() =>
              baiduReady ? setWorkspace('settings') : setBaiduWizardModalOpen(true)
            }
            title={
              baiduReady
                ? `${baiduAuth.userName?.trim() || '百度网盘'} · ${vipInfo.label}`
                : baiduPartial
                  ? '百度网盘待完成配置'
                  : '连接百度网盘'
            }
            className="min-w-0 px-2 py-1.5 rounded-lg bg-[#161920] hover:bg-[#1C2029] border border-white/[0.07] hover:border-white/[0.13] transition-colors text-left"
          >
            <div className="flex items-center justify-between gap-1">
              <span className="inline-flex items-center gap-1 min-w-0">
                {baiduReady ? (
                  <CheckCircle2 className="w-3 h-3 text-emerald-400 shrink-0" />
                ) : baiduPartial ? (
                  <AlertCircle className="w-3 h-3 text-amber-400 shrink-0" />
                ) : (
                  <Cloud className="w-3 h-3 text-[#636978] shrink-0" />
                )}
                <span className="text-[11px] font-medium text-[#ECEEF2] whitespace-nowrap">
                  网盘
                </span>
              </span>
              {baiduReady && baiduAuth.vipType > 0 ? (
                <span className="text-[11px] font-mono font-medium text-[#D4A853] shrink-0 leading-none">
                  {baiduAuth.vipType >= 2 ? 'SVIP' : 'VIP'}
                </span>
              ) : (
                <span
                  className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                    baiduReady
                      ? 'bg-emerald-400'
                      : baiduPartial
                        ? 'bg-amber-400'
                        : 'bg-[#636978]'
                  }`}
                />
              )}
            </div>
            <p className="text-[11px] text-[#636978] truncate mt-0.5 leading-tight">
              {baiduReady
                ? baiduAuth.userName?.trim() || '百度网盘'
                : baiduPartial
                  ? '待完成配置'
                  : '未连接'}
            </p>
          </button>
        </div>

        {/* Tier 2: Compact Hardware Transport Cards */}
        {showDapTransportCard && (
          <button
            type="button"
            onClick={() => setWorkspace('dap')}
            title={dapDevice?.name || '打开播放器管理'}
            className={`w-full flex flex-col gap-1 px-2 py-1.5 rounded-lg bg-[#161920] hover:bg-[#1C2029] border transition-colors text-left ${
              activeWorkspace === 'dap'
                ? 'border-[#D4A853]/30'
                : 'border-white/[0.07] hover:border-white/[0.13]'
            }`}
          >
            <div className="flex items-center gap-2 w-full">
              <div
                className={`w-5 h-5 rounded flex items-center justify-center shrink-0 ${
                  dapDiag
                    ? 'bg-amber-500/12 text-amber-400 border border-amber-500/25'
                    : 'bg-emerald-500/12 text-emerald-400 border border-emerald-500/20'
                }`}
              >
                {dapScanning || dapSyncing || dapEnriching ? (
                  <Loader2 className="w-3 h-3 animate-spin text-[#D4A853]" />
                ) : dapDiag ? (
                  <AlertCircle className="w-3 h-3" />
                ) : dapDevice?.transport === 'lanWifi' ? (
                  <Wifi className="w-3 h-3" />
                ) : (
                  <Smartphone className="w-3 h-3" />
                )}
              </div>
              <div className="min-w-0 flex-1">
                <div className="flex items-center justify-between gap-1">
                  <span className="text-[11px] font-medium text-[#ECEEF2] truncate leading-tight">
                    {dapDevice?.name || (dapScanning ? '正在识别播放器...' : '播放器')}
                  </span>
                  {dapDiag ? (
                    <span className="text-[11px] font-medium text-amber-300 shrink-0 leading-none">
                      需处理
                    </span>
                  ) : dapDevice ? (
                    <span className="text-[11px] font-mono text-emerald-300 shrink-0 leading-none">
                      {dapDevice.transport === 'lanWifi'
                        ? 'Wi-Fi'
                        : dapDevice.transport === 'wpdMtp'
                          ? 'MTP'
                          : 'TF'}
                    </span>
                  ) : (
                    <span className="text-[11px] font-mono text-[#D4A853] shrink-0 leading-none">
                      扫描中
                    </span>
                  )}
                </div>
                <p className="text-[11px] font-mono tabular-nums text-[#636978] truncate mt-0.5 leading-tight">
                  {dapSyncing
                    ? `同步中 · ${dapSyncPct}%`
                    : dapEnriching
                      ? dapEnrichTotal > 0
                        ? `解析封面与码率 ${dapEnrichDone}/${dapEnrichTotal}`
                        : '解析封面与码率...'
                      : dapDiag
                        ? dapDiag.title
                        : dapConnected && dapDevice
                          ? `可用 ${formatBytes(dapFreeBytes)} · ${dapSnapshot.totalTracks} 首`
                          : '正在读取设备存储...'}
                </p>
              </div>
            </div>

            {dapSyncing ? (
              <div className="w-full h-[3px] rounded-full bg-white/[0.08] overflow-hidden">
                <div
                  className="h-full bg-[#D4A853] transition-all duration-300"
                  style={{ width: `${Math.max(6, dapSyncPct)}%` }}
                />
              </div>
            ) : dapEnriching && dapEnrichTotal > 0 ? (
              <div className="w-full h-[3px] rounded-full bg-white/[0.08] overflow-hidden">
                <div
                  className="h-full bg-[#D4A853] transition-all duration-300"
                  style={{ width: `${dapEnrichPct}%` }}
                />
              </div>
            ) : null}
          </button>
        )}

        {hasOpticalDrive && (
          <div
            className={`w-full flex flex-col gap-1 px-2 py-1.5 rounded-lg bg-[#161920] hover:bg-[#1C2029] border transition-colors ${
              activeWorkspace === 'optical'
                ? 'border-[#D4A853]/30'
                : 'border-white/[0.07] hover:border-white/[0.13]'
            }`}
          >
            <div className="flex items-center gap-1.5 w-full">
              <button
                type="button"
                onClick={() => setWorkspace('optical')}
                title={
                  opticalDiscLoaded
                    ? `${opticalPrimaryLabel} · 点击打开光驱转盘`
                    : `${activeOpticalDrive?.friendlyName || cleanDriveModel} · 点击打开光驱转盘`
                }
                className="flex items-center gap-2 min-w-0 flex-1 text-left"
              >
                <div
                  className={`w-5 h-5 rounded flex items-center justify-center shrink-0 ${
                    opticalState === 'error'
                      ? 'bg-amber-500/12 text-amber-400 border border-amber-500/25'
                      : opticalDiscLoaded
                        ? 'bg-emerald-500/12 text-emerald-400 border border-emerald-500/20'
                        : 'bg-white/[0.05] text-[#9BA1AE] border border-white/[0.08]'
                  }`}
                >
                  {opticalRipRunning || opticalState === 'loading' ? (
                    <Loader2 className="w-3 h-3 animate-spin text-[#D4A853]" />
                  ) : (
                    <Disc className="w-3 h-3" />
                  )}
                </div>
                <div className="min-w-0 flex-1">
                  <div className="flex items-center justify-between gap-1">
                    <span
                      title={opticalPrimaryLabel}
                      className="text-[11px] font-medium text-[#ECEEF2] truncate leading-tight"
                    >
                      {opticalPrimaryLabel}
                    </span>
                    <span
                      className={`text-[11px] font-mono tabular-nums font-medium shrink-0 leading-none ${
                        opticalDiscLoaded
                          ? 'text-emerald-300'
                          : opticalState === 'loading'
                            ? 'text-[#D4A853]'
                            : opticalState === 'error'
                              ? 'text-amber-300'
                              : 'text-[#9BA1AE]'
                      }`}
                    >
                      {opticalTagLabel}
                    </span>
                  </div>
                  <p className="text-[11px] font-mono tabular-nums text-[#636978] truncate mt-0.5 leading-tight">
                    {opticalRipRunning
                      ? `抓轨中 · ${opticalRipPct}%`
                      : opticalState === 'loading'
                        ? '正在读取 TOC...'
                        : opticalState === 'error'
                          ? opticalSnapshot?.errorMessage || '碟片读取异常'
                          : opticalDiscLoaded
                            ? `${
                                opticalSnapshot?.artist?.trim()
                                  ? `${opticalSnapshot.artist.trim()} · `
                                  : ''
                              }${opticalSnapshot?.trackCount ?? 0} 首${
                                opticalDriveLetter ? ` · ${opticalDriveLetter}` : ''
                              }`
                            : '空仓就绪'}
                  </p>
                </div>
              </button>

              {opticalState !== 'loading' && (
                <button
                  type="button"
                  disabled={!canEjectOptical}
                  onClick={(e) => void handleEjectOptical(e)}
                  aria-label="弹出光驱仓门"
                  title={
                    opticalDiscLoaded
                      ? `弹出碟片 (${opticalDriveLetter || '光驱'})`
                      : `弹出仓门 (${opticalDriveLetter || '光驱'})`
                  }
                  className="w-6 h-6 rounded-md bg-[#0C0D10]/70 hover:bg-[#D4A853]/15 border border-white/[0.08] hover:border-[#D4A853]/35 text-[#9BA1AE] hover:text-[#D4A853] flex items-center justify-center shrink-0 transition-colors disabled:opacity-50"
                >
                  {ejectBusy ? (
                    <Loader2 className="w-3 h-3 animate-spin text-[#D4A853]" />
                  ) : (
                    <ArrowUpFromLine className="w-3 h-3" />
                  )}
                </button>
              )}
            </div>

            {opticalRipRunning && (
              <div className="w-full h-[3px] rounded-full bg-white/[0.08] overflow-hidden">
                <div
                  className="h-full bg-[#D4A853] transition-all duration-200"
                  style={{ width: `${Math.max(6, opticalRipPct)}%` }}
                />
              </div>
            )}
          </div>
        )}
      </div>
    </aside>
  );
};
