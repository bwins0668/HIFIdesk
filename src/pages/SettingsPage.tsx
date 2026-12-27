import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Code2,
  Copy,
  Disc3,
  Download,
  FolderOpen,
  Globe,
  HardDrive,
  Headphones,
  Image as ImageIcon,
  Loader2,
  LogIn,
  LogOut,
  Plus,
  RefreshCw,
  RotateCcw,
  Smartphone,
  Trash2,
  Unlink,
  Upload,
  UserCheck,
  Wifi,
} from 'lucide-react';
import type { AppSettings } from '../types/ipc';
import {
  formatBytes,
  formatRelativeTime,
  isTauriRuntime,
  parseIpcError,
  pickFolder,
  renderFolderTemplate,
  tauriApi,
} from '../api/tauri';
import { BaiduSetupWizard } from '../components/BaiduSetupWizard';
import { useAppStore } from '../store/useAppStore';
import {
  formatFriendlyDeviceName,
  sanitizeFallbackReason,
} from '../utils/audioFormat';

type SettingsTab = 'accounts' | 'audio' | 'storage' | 'maintenance';

const SETTINGS_TABS: {
  id: SettingsTab;
  label: string;
  icon: React.ComponentType<{ className?: string }>;
}[] = [
  { id: 'accounts', label: '账号与通道', icon: UserCheck },
  { id: 'audio', label: '音频与 DAC', icon: Headphones },
  { id: 'storage', label: '曲库与存储', icon: HardDrive },
  { id: 'maintenance', label: '备份与维护', icon: RotateCcw },
];

const TEMPLATE_TOKENS = ['{artist}', '{album}', '{format}'] as const;
const DAP_CACHE_LIMIT_BYTES = 2 * 1024 * 1024 * 1024; // 2 GB
const RAM_PRELOAD_OPTIONS: readonly { value: number; label: string }[] = [
  { value: 0, label: '关闭' },
  { value: 256, label: '256 MB' },
  { value: 512, label: '512 MB' },
  { value: 1024, label: '1024 MB' },
];

type OpticalAutoActionMode = 'notify' | 'open' | 'play';

const OPTICAL_AUTO_ACTION_OPTIONS: readonly {
  value: OpticalAutoActionMode;
  label: string;
}[] = [
  { value: 'notify', label: '弹窗提示' },
  { value: 'open', label: '打开光驱页' },
  { value: 'play', label: '自动播放' },
];

interface LibraryRootHealthItem {
  path: string;
  isDefault: boolean;
  online: boolean;
  albumCount: number;
  trackCount: number;
  totalBytes: number;
}

interface MusicDirectoryHealthRow {
  key: string;
  path: string;
  rawSettingPath: string;
  isDefault: boolean;
  unconfigured?: boolean;
  health: LibraryRootHealthItem | null;
}

function normalizePathKey(raw: string): string {
  return raw.trim().replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase();
}

export const SettingsPage: React.FC = () => {
  const siteAuth = useAppStore((s) => s.siteAuth);
  const settings = useAppStore((s) => s.settings);
  const abCompareActive = useAppStore((s) => s.abCompare.active);
  const audioDevices = useAppStore((s) => s.audioDevices);
  const activeAudioDevice = useAppStore((s) => s.playback.activeAudioDevice);
  const activeDeviceName = useAppStore((s) => s.playback.activeDeviceName);
  const deviceFallbackReason = useAppStore((s) => s.playback.deviceFallbackReason);
  const bitPerfectMode = useAppStore((s) => s.playback.bitPerfectMode);
  const wasapiExclusive = useAppStore((s) => s.playback.wasapiExclusive);
  const idleExclusiveReleased = useAppStore((s) => Boolean(s.playback.idleExclusiveReleased));
  const dapSnapshot = useAppStore((s) => s.dapSnapshot);
  const dapCacheStats = useAppStore((s) => s.dapCacheStats);
  const pcLanStatus = useAppStore((s) => s.pcLanStatus);
  const pcLanBusy = useAppStore((s) => s.pcLanBusy);
  const journalSyncing = useAppStore((s) => s.journalSyncing);
  const opticalDriveCount = useAppStore((s) => s.opticalSnapshot?.drives?.length ?? 0);
  const opticalDriveLabel = useAppStore((s) => {
    const snap = s.opticalSnapshot;
    if (!snap?.drives?.length) return '';
    const matched =
      snap.drives.find((d) => d.driveLetter === snap.activeDrive) ?? snap.drives[0];
    return matched?.friendlyName || snap.activeDrive || '';
  });
  const coverAutoProgress = useAppStore((s) => s.coverAutoProgress);
  const localAlbumsCount = useAppStore((s) => s.localAlbums.length);
  const pruningLibrary = useAppStore((s) => s.pruningLibrary);

  const setLoginModalOpen = useAppStore((s) => s.setLoginModalOpen);
  const setWorkspace = useAppStore((s) => s.setWorkspace);
  const setBatchPurityModalOpen = useAppStore((s) => s.setBatchPurityModalOpen);
  const setDuplicateEditionsModalOpen = useAppStore((s) => s.setDuplicateEditionsModalOpen);
  const pruneMissingLibrary = useAppStore((s) => s.pruneMissingLibrary);
  const refreshSiteAuth = useAppStore((s) => s.refreshSiteAuth);
  const loadAudioDevices = useAppStore((s) => s.loadAudioDevices);
  const setAudioDevice = useAppStore((s) => s.setAudioDevice);
  const setWasapiExclusive = useAppStore((s) => s.setWasapiExclusive);
  const setBitPerfectMode = useAppStore((s) => s.setBitPerfectMode);
  const applyAudiophileSettings = useAppStore((s) => s.applyAudiophileSettings);
  const setDsdOutputMode = useAppStore((s) => s.setDsdOutputMode);
  const setRamPreloadMaxMb = useAppStore((s) => s.setRamPreloadMaxMb);
  const setReleaseExclusiveOnPause = useAppStore((s) => s.setReleaseExclusiveOnPause);
  const setMediaKeysEnabled = useAppStore((s) => s.setMediaKeysEnabled);
  const exportBackupBundle = useAppStore((s) => s.exportBackupBundle);
  const importBackupBundle = useAppStore((s) => s.importBackupBundle);
  const exportJournalSnapshot = useAppStore((s) => s.exportJournalSnapshot);
  const importJournalSnapshot = useAppStore((s) => s.importJournalSnapshot);
  const syncDapJournal = useAppStore((s) => s.syncDapJournal);
  const autoFetchMissingCovers = useAppStore((s) => s.autoFetchMissingCovers);
  const loadDapCacheStats = useAppStore((s) => s.loadDapCacheStats);
  const clearDapCache = useAppStore((s) => s.clearDapCache);
  const bindDapCustomFolder = useAppStore((s) => s.bindDapCustomFolder);
  const unbindDapCustomFolder = useAppStore((s) => s.unbindDapCustomFolder);
  const refreshPcLanStatus = useAppStore((s) => s.refreshPcLanStatus);
  const setPcLanShareEnabled = useAppStore((s) => s.setPcLanShareEnabled);
  const regeneratePcLanPin = useAppStore((s) => s.regeneratePcLanPin);
  const saveSettings = useAppStore((s) => s.saveSettings);
  const pushToast = useAppStore((s) => s.pushToast);

  const [activeTab, setActiveTab] = useState<SettingsTab>('accounts');
  const [draft, setDraft] = useState<AppSettings>(() => ({
    ...settings,
    ramPreloadMaxMb: settings.ramPreloadMaxMb ?? 512,
    antiPopDrainEnabled: settings.antiPopDrainEnabled ?? true,
    releaseExclusiveOnPause: settings.releaseExclusiveOnPause ?? true,
    autoMatchOnlineLyrics: settings.autoMatchOnlineLyrics ?? true,
    opticalAutoAction: settings.opticalAutoAction ?? 'notify',
    opticalRipTargetDir: settings.opticalRipTargetDir ?? '',
  }));
  const [autoSaveState, setAutoSaveState] = useState<'idle' | 'saving' | 'saved'>('idle');
  const [checkingSite, setCheckingSite] = useState(false);
  const [webviewSiteLoading, setWebviewSiteLoading] = useState(false);
  const [loggingOutSite, setLoggingOutSite] = useState(false);
  const [refreshingDevices, setRefreshingDevices] = useState(false);
  const [switchingAudio, setSwitchingAudio] = useState(false);
  const [togglingMediaKeys, setTogglingMediaKeys] = useState(false);
  const [fetchingCovers, setFetchingCovers] = useState(false);
  const [clearingCache, setClearingCache] = useState(false);
  const [exportingBackup, setExportingBackup] = useState(false);
  const [importingBackup, setImportingBackup] = useState(false);
  const [exportingJournal, setExportingJournal] = useState(false);
  const [importingJournal, setImportingJournal] = useState(false);
  const [copiedPcLanAddr, setCopiedPcLanAddr] = useState(false);

  // Storage roots live health telemetry
  const [rootsHealth, setRootsHealth] = useState<LibraryRootHealthItem[]>([]);
  const [rootsHealthLoading, setRootsHealthLoading] = useState(false);
  const [cleaningOfflineDirs, setCleaningOfflineDirs] = useState(false);
  const [pruneOnCleanOffline, setPruneOnCleanOffline] = useState(true);

  // Advanced Site rules JSON accordion (collapsed by default)
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [rulesEditorOpen, setRulesEditorOpen] = useState(false);
  const [rulesJson, setRulesJson] = useState('');
  const [rulesBusy, setRulesBusy] = useState(false);

  const debounceRef = useRef<number | null>(null);
  const copyPcLanTimerRef = useRef<number | null>(null);
  const rootsHealthReqRef = useRef(0);

  const extraDirsKey = (settings.extraLibraryDirs ?? []).join('\n');

  const refreshRootsHealth = useCallback(async () => {
    if (!isTauriRuntime()) {
      setRootsHealth([]);
      setRootsHealthLoading(false);
      return;
    }
    const seq = ++rootsHealthReqRef.current;
    setRootsHealthLoading(true);
    try {
      const rows = await tauriApi.libraryInspectRootsHealth();
      if (rootsHealthReqRef.current === seq) {
        setRootsHealth(Array.isArray(rows) ? rows : []);
      }
    } catch {
      if (rootsHealthReqRef.current === seq) {
        setRootsHealth([]);
      }
    } finally {
      if (rootsHealthReqRef.current === seq) {
        setRootsHealthLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    if (activeTab !== 'storage') return;
    void refreshRootsHealth();
    void refreshPcLanStatus();
  }, [
    activeTab,
    settings.defaultDownloadDir,
    extraDirsKey,
    localAlbumsCount,
    refreshRootsHealth,
    refreshPcLanStatus,
  ]);

  useEffect(() => {
    setDraft({
      ...settings,
      ramPreloadMaxMb: settings.ramPreloadMaxMb ?? 512,
      antiPopDrainEnabled: settings.antiPopDrainEnabled ?? true,
      releaseExclusiveOnPause: settings.releaseExclusiveOnPause ?? true,
      autoMatchOnlineLyrics: settings.autoMatchOnlineLyrics ?? true,
      opticalAutoAction: settings.opticalAutoAction ?? 'notify',
      opticalRipTargetDir: settings.opticalRipTargetDir ?? '',
    });
  }, [settings]);

  useEffect(() => {
    void loadAudioDevices();
    void loadDapCacheStats();
    void refreshPcLanStatus();
  }, [loadAudioDevices, loadDapCacheStats, refreshPcLanStatus]);

  // Immediate auto-save helper for discrete controls
  const commitSettingsImmediate = async (next: AppSettings) => {
    if (debounceRef.current) {
      window.clearTimeout(debounceRef.current);
      debounceRef.current = null;
    }
    setDraft(next);
    setAutoSaveState('saving');
    const ok = await saveSettings(next, { silent: true });
    setAutoSaveState(ok ? 'saved' : 'idle');
  };

  // Debounced 500ms auto-save for text inputs
  const updateDraftDebounced = (updater: (prev: AppSettings) => AppSettings) => {
    setDraft((prev) => {
      const next = updater(prev);
      setAutoSaveState('saving');
      if (debounceRef.current) {
        window.clearTimeout(debounceRef.current);
      }
      debounceRef.current = window.setTimeout(async () => {
        const ok = await saveSettings(next, { silent: true });
        setAutoSaveState(ok ? 'saved' : 'idle');
      }, 500);
      return next;
    });
  };

  useEffect(() => {
    if (!rulesEditorOpen) return;
    const onCaptureKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      if (document.querySelector('[data-top-modal="true"], [role="dialog"], [aria-modal="true"]')) {
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      if (!rulesBusy) {
        setRulesEditorOpen(false);
      }
    };
    window.addEventListener('keydown', onCaptureKeyDown, true);
    return () => window.removeEventListener('keydown', onCaptureKeyDown, true);
  }, [rulesEditorOpen, rulesBusy]);

  useEffect(() => {
    return () => {
      if (debounceRef.current) {
        window.clearTimeout(debounceRef.current);
      }
      if (copyPcLanTimerRef.current !== null) {
        window.clearTimeout(copyPcLanTimerRef.current);
      }
    };
  }, []);

  const handleSelectTab = (tab: SettingsTab) => {
    setActiveTab(tab);
    document.getElementById('hiresdesk-main-scroll')?.scrollTo({ top: 0 });
  };

  const handlePickDownloadDir = async () => {
    const picked = await pickFolder(
      '选择默认下载与解压目录',
      draft.defaultDownloadDir || undefined,
    );
    if (picked) {
      await commitSettingsImmediate({ ...draft, defaultDownloadDir: picked });
    }
  };

  const handlePickOpticalRipDir = async () => {
    const initialDir =
      (draft.opticalRipTargetDir || '').trim() ||
      (draft.defaultDownloadDir || '').trim() ||
      undefined;
    const picked = await pickFolder('选择光盘无损抓轨保存目录', initialDir);
    if (picked) {
      await commitSettingsImmediate({ ...draft, opticalRipTargetDir: picked });
    }
  };

  const handleResetOpticalRipDir = async () => {
    if (!(draft.opticalRipTargetDir || '').trim()) return;
    await commitSettingsImmediate({ ...draft, opticalRipTargetDir: '' });
  };

  const handleAddExtraDir = async () => {
    const picked = await pickFolder('添加额外本地音乐扫描目录');
    if (picked && !draft.extraLibraryDirs.includes(picked)) {
      await commitSettingsImmediate({
        ...draft,
        extraLibraryDirs: [...draft.extraLibraryDirs, picked],
      });
    }
  };

  const handleRemoveExtraDir = async (dir: string) => {
    await commitSettingsImmediate({
      ...draft,
      extraLibraryDirs: draft.extraLibraryDirs.filter((item) => item !== dir),
    });
  };

  const healthByPathKey = useMemo(() => {
    const map = new Map<string, LibraryRootHealthItem>();
    for (const item of rootsHealth) {
      const key = normalizePathKey(item.path);
      if (key) {
        map.set(key, item);
      }
    }
    return map;
  }, [rootsHealth]);

  const directoryHealthRows = useMemo<MusicDirectoryHealthRow[]>(() => {
    const rows: MusicDirectoryHealthRow[] = [];
    const defaultFromApi = rootsHealth.find((item) => item.isDefault) ?? null;
    const configuredDefault = (draft.defaultDownloadDir || '').trim();
    const savedDefault = (settings.defaultDownloadDir || '').trim();
    const effectiveDefaultPath = configuredDefault || defaultFromApi?.path?.trim() || '';

    if (effectiveDefaultPath) {
      const directMatch = healthByPathKey.get(normalizePathKey(effectiveDefaultPath)) ?? null;
      const fallbackDefault =
        !directMatch && normalizePathKey(configuredDefault) === normalizePathKey(savedDefault)
          ? defaultFromApi
          : null;
      rows.push({
        key: `default::${effectiveDefaultPath}`,
        path: effectiveDefaultPath,
        rawSettingPath: configuredDefault,
        isDefault: true,
        health: directMatch ?? fallbackDefault,
      });
    } else {
      rows.push({
        key: 'default::unconfigured',
        path: '',
        rawSettingPath: '',
        isDefault: true,
        unconfigured: true,
        health: null,
      });
    }

    for (const dir of draft.extraLibraryDirs ?? []) {
      const trimmed = dir.trim();
      if (!trimmed) continue;
      rows.push({
        key: `extra::${dir}`,
        path: trimmed,
        rawSettingPath: dir,
        isDefault: false,
        health: healthByPathKey.get(normalizePathKey(trimmed)) ?? null,
      });
    }

    return rows;
  }, [
    draft.defaultDownloadDir,
    draft.extraLibraryDirs,
    healthByPathKey,
    rootsHealth,
    settings.defaultDownloadDir,
  ]);

  const offlineExtraDirs = useMemo(() => {
    return (draft.extraLibraryDirs ?? []).filter((dir) => {
      const key = normalizePathKey(dir);
      if (!key) return false;
      const health = healthByPathKey.get(key);
      return health !== undefined && !health.online;
    });
  }, [draft.extraLibraryDirs, healthByPathKey]);

  const handleOpenRootFolder = async (folderPath: string) => {
    const target = folderPath.trim();
    if (!target) return;
    try {
      await tauriApi.systemOpenFolder(target);
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '打开目录失败',
        description: parseIpcError(err).message,
      });
    }
  };

  const handleRemoveOfflineExtraDirs = async () => {
    if (offlineExtraDirs.length === 0 || cleaningOfflineDirs || pruningLibrary) return;
    const offlineKeys = new Set(offlineExtraDirs.map(normalizePathKey));
    const nextExtraDirs = (draft.extraLibraryDirs ?? []).filter(
      (dir) => !offlineKeys.has(normalizePathKey(dir)),
    );
    const removedCount = (draft.extraLibraryDirs ?? []).length - nextExtraDirs.length;
    if (removedCount <= 0) return;

    setCleaningOfflineDirs(true);
    try {
      await commitSettingsImmediate({
        ...draft,
        extraLibraryDirs: nextExtraDirs,
      });
      if (pruneOnCleanOffline) {
        await pruneMissingLibrary();
      } else {
        pushToast({
          tone: 'success',
          title: `已移除 ${removedCount} 个离线失效扫描目录`,
        });
      }
      await refreshRootsHealth();
    } finally {
      setCleaningOfflineDirs(false);
    }
  };

  const handleLaunchBatchPurity = () => {
    setWorkspace('library');
    setBatchPurityModalOpen(true);
  };

  const handleLaunchDuplicateEditions = () => {
    setWorkspace('library');
    setDuplicateEditionsModalOpen(true);
  };

  const handleBindDapRootInSettings = async () => {
    const picked = await pickFolder('选择要绑定的便携播放器 TF 扩展卡或目录');
    if (picked) {
      await bindDapCustomFolder(picked);
    }
  };

  const handleCopyPcLanAddress = async (addr: string) => {
    if (!addr) return;
    try {
      await navigator.clipboard.writeText(addr);
      setCopiedPcLanAddr(true);
      if (copyPcLanTimerRef.current !== null) {
        window.clearTimeout(copyPcLanTimerRef.current);
      }
      copyPcLanTimerRef.current = window.setTimeout(() => {
        setCopiedPcLanAddr(false);
        copyPcLanTimerRef.current = null;
      }, 1800);
    } catch {
      pushToast({ tone: 'warning', title: '复制地址失败' });
    }
  };

  const handleCheckSiteAuth = async () => {
    setCheckingSite(true);
    try {
      const res = await refreshSiteAuth();
      pushToast({
        tone: res.loggedIn ? 'success' : 'warning',
        title: res.loggedIn ? '官网会话有效' : '官网尚未登录或会话已过期',
        description: res.phoneMasked || undefined,
      });
    } finally {
      setCheckingSite(false);
    }
  };

  const handleSiteWebviewLogin = async () => {
    setWebviewSiteLoading(true);
    try {
      const status = await tauriApi.siteOpenWebviewLogin();
      await refreshSiteAuth();
      if (status.loggedIn) {
        pushToast({
          tone: 'success',
          title: '官网网页登录成功',
          description: status.phoneMasked || undefined,
        });
      }
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '网页登录失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setWebviewSiteLoading(false);
    }
  };

  const handleSiteLogout = async () => {
    setLoggingOutSite(true);
    try {
      await tauriApi.siteLogout();
      await refreshSiteAuth();
      pushToast({ tone: 'info', title: '已退出官网账号' });
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '退出失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setLoggingOutSite(false);
    }
  };

  const handleAudioDeviceChange = async (deviceId: string) => {
    setSwitchingAudio(true);
    const normalized = deviceId || 'auto';
    setDraft((d) => ({ ...d, audioDeviceId: normalized }));
    try {
      await setAudioDevice(normalized);
      setAutoSaveState('saved');
    } finally {
      setSwitchingAudio(false);
    }
  };

  const handleWasapiToggle = async (enabled: boolean) => {
    setSwitchingAudio(true);
    setDraft((d) => ({ ...d, wasapiExclusive: enabled }));
    try {
      await setWasapiExclusive(enabled);
      setAutoSaveState('saved');
    } finally {
      setSwitchingAudio(false);
    }
  };

  const handleBitPerfectToggle = async (enabled: boolean) => {
    setSwitchingAudio(true);
    setDraft((d) => ({ ...d, bitPerfectMode: enabled }));
    try {
      await setBitPerfectMode(enabled);
      setAutoSaveState('saved');
    } finally {
      setSwitchingAudio(false);
    }
  };

  const handleAudiophileSettingsChange = async (patch: {
    autoSwitchUsbDac?: boolean;
    dacLockDelayMs?: number;
    dsdTargetSampleRate?: number;
  }) => {
    const nextOpts = {
      autoSwitchUsbDac: patch.autoSwitchUsbDac ?? (draft.autoSwitchUsbDac ?? true),
      dacLockDelayMs: patch.dacLockDelayMs ?? (draft.dacLockDelayMs ?? 150),
      dsdTargetSampleRate: patch.dsdTargetSampleRate ?? (draft.dsdTargetSampleRate ?? 176400),
    };
    setSwitchingAudio(true);
    setDraft((d) => ({ ...d, ...nextOpts }));
    try {
      await applyAudiophileSettings(nextOpts);
      setAutoSaveState('saved');
    } finally {
      setSwitchingAudio(false);
    }
  };

  const handleDsdOutputModeChange = async (mode: 'pcm' | 'native') => {
    setSwitchingAudio(true);
    setDraft((d) => ({ ...d, dsdOutputMode: mode }));
    try {
      await setDsdOutputMode(mode);
      setAutoSaveState('saved');
    } finally {
      setSwitchingAudio(false);
    }
  };

  const handleRamPreloadChange = async (maxMb: number) => {
    setSwitchingAudio(true);
    setDraft((d) => ({ ...d, ramPreloadMaxMb: maxMb }));
    try {
      await setRamPreloadMaxMb(maxMb);
      setAutoSaveState('saved');
    } finally {
      setSwitchingAudio(false);
    }
  };

  const handleReleaseExclusiveOnPauseToggle = async (enabled: boolean) => {
    setSwitchingAudio(true);
    setDraft((d) => ({ ...d, releaseExclusiveOnPause: enabled }));
    try {
      if (typeof setReleaseExclusiveOnPause === 'function') {
        await setReleaseExclusiveOnPause(enabled);
        setAutoSaveState('saved');
      } else {
        await commitSettingsImmediate({
          ...draft,
          releaseExclusiveOnPause: enabled,
        });
      }
    } finally {
      setSwitchingAudio(false);
    }
  };

  const handleMediaKeysToggle = async (enabled: boolean) => {
    setTogglingMediaKeys(true);
    setDraft((d) => ({ ...d, mediaKeysEnabled: enabled }));
    try {
      await setMediaKeysEnabled(enabled);
      setAutoSaveState('saved');
    } finally {
      setTogglingMediaKeys(false);
    }
  };

  const handleManualBackfillCovers = async () => {
    if (fetchingCovers || coverAutoProgress?.running) return;
    setFetchingCovers(true);
    try {
      await autoFetchMissingCovers(true);
    } finally {
      setFetchingCovers(false);
    }
  };

  const handleClearDapCache = async () => {
    if (clearingCache) return;
    setClearingCache(true);
    try {
      await clearDapCache();
    } finally {
      setClearingCache(false);
    }
  };

  const handleExportBackup = async () => {
    if (exportingBackup || importingBackup) return;
    setExportingBackup(true);
    try {
      await exportBackupBundle();
    } finally {
      setExportingBackup(false);
    }
  };

  const handleImportBackup = async () => {
    if (exportingBackup || importingBackup) return;
    setImportingBackup(true);
    try {
      await importBackupBundle();
    } finally {
      setImportingBackup(false);
    }
  };

  const handleExportJournalSnapshot = async () => {
    if (exportingJournal || importingJournal) return;
    setExportingJournal(true);
    try {
      await exportJournalSnapshot();
    } finally {
      setExportingJournal(false);
    }
  };

  const handleImportJournalSnapshot = async () => {
    if (exportingJournal || importingJournal) return;
    setImportingJournal(true);
    try {
      await importJournalSnapshot();
    } finally {
      setImportingJournal(false);
    }
  };

  const handleSyncDapJournal = async () => {
    const dev = dapSnapshot.device;
    if (!dev || !dev.connected || dev.transport !== 'lanWifi' || journalSyncing) return;
    await syncDapJournal(dev.deviceId);
  };

  const handleExportRules = async () => {
    setRulesBusy(true);
    try {
      const json = await tauriApi.siteExportRules();
      setRulesJson(json);
      setRulesEditorOpen(true);
      await navigator.clipboard.writeText(json).catch(() => {});
      pushToast({
        tone: 'success',
        title: '已导出当前站点解析规则',
        description: 'JSON 已加载至编辑器并复制到剪贴板',
      });
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '导出规则失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setRulesBusy(false);
    }
  };

  const handleImportRules = async () => {
    if (!rulesJson.trim()) {
      pushToast({ tone: 'warning', title: '请先输入或粘贴规则 JSON' });
      return;
    }
    setRulesBusy(true);
    try {
      JSON.parse(rulesJson);
      await tauriApi.siteImportRules(rulesJson);
      pushToast({ tone: 'success', title: '站点解析规则已热更新生效' });
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '导入规则失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setRulesBusy(false);
    }
  };

  const handleResetRules = async () => {
    setRulesBusy(true);
    try {
      const resetJson = await tauriApi.siteResetRules();
      setRulesJson(resetJson);
      pushToast({ tone: 'success', title: '已恢复内置默认解析规则' });
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '恢复默认规则失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setRulesBusy(false);
    }
  };

  const handleDownloadRulesFile = () => {
    if (!rulesJson.trim()) return;
    const blob = new Blob([rulesJson], { type: 'application/json;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = 'site_rules.json';
    a.click();
    URL.revokeObjectURL(url);
  };

  const handleUploadRulesFile = (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === 'string') {
        setRulesJson(reader.result);
        setAdvancedOpen(true);
        setRulesEditorOpen(true);
      }
    };
    reader.readAsText(file, 'utf-8');
    e.target.value = '';
  };

  const previewFolder = renderFolderTemplate(draft.folderTemplate);
  const savedAudioDeviceId = draft.audioDeviceId || 'auto';
  const isSavedAudioDeviceOffline =
    savedAudioDeviceId !== 'auto' &&
    audioDevices.length > 0 &&
    !audioDevices.some((dev) => dev.id === savedAudioDeviceId);
  const safeDeviceFallbackReason = sanitizeFallbackReason(deviceFallbackReason);
  const friendlySavedDeviceName =
    formatFriendlyDeviceName(settings.audioDeviceName) || '已保存的音频设备';
  const matchedActiveDev = audioDevices.find((d) => d.id === activeAudioDevice);
  const friendlyActiveDeviceName =
    formatFriendlyDeviceName(activeDeviceName) ||
    formatFriendlyDeviceName(matchedActiveDev?.name) ||
    '系统默认输出';
  const usbDacDevices = audioDevices.filter((dev) => dev.isUsbDac && dev.id !== 'auto');
  const dsdOutputMode: 'pcm' | 'native' =
    draft.dsdOutputMode === 'native' || draft.dsdOutputMode === 'dop' ? 'native' : 'pcm';
  const ramPreloadMaxMb = draft.ramPreloadMaxMb ?? 512;

  const cacheBytes = dapCacheStats?.totalBytes ?? 0;
  const cacheFiles = dapCacheStats?.filesCount ?? 0;
  const cachePct = Math.min(100, Math.round((cacheBytes / DAP_CACHE_LIMIT_BYTES) * 100));

  const releaseExclusiveOnPause =
    draft.releaseExclusiveOnPause ?? settings.releaseExclusiveOnPause ?? true;
  const rawOpticalAction = draft.opticalAutoAction ?? settings.opticalAutoAction ?? 'notify';
  const opticalAutoAction: OpticalAutoActionMode =
    rawOpticalAction === 'open' || rawOpticalAction === 'play' ? rawOpticalAction : 'notify';
  const customOpticalRipDir = (
    draft.opticalRipTargetDir ??
    settings.opticalRipTargetDir ??
    ''
  ).trim();
  const effectiveOpticalRipDir =
    customOpticalRipDir || (draft.defaultDownloadDir || settings.defaultDownloadDir || '').trim();

  const pcLanEnabled = Boolean(
    pcLanStatus ? pcLanStatus.running || pcLanStatus.enabled : settings.pcLanShareEnabled,
  );
  const pcLanRunning = Boolean(pcLanStatus?.running);
  const pcLanPort = pcLanStatus?.httpPort || 28930;
  const pcLanAddress = pcLanStatus?.localIp ? `${pcLanStatus.localIp}:${pcLanPort}` : '';
  const dapDevice = dapSnapshot.device;
  const isLanDapConnected = Boolean(dapDevice?.connected && dapDevice.transport === 'lanWifi');

  return (
    <div className="min-h-full flex flex-col">
      {/* Sticky Header with 4-Tab Bar */}
      <header className="sticky top-0 z-20 bg-[#0C0D10]/90 backdrop-blur-xl border-b border-white/[0.06] px-6 py-4 space-y-3.5">
        <div className="flex flex-wrap items-center justify-between gap-4">
          <h2 className="text-[18px] font-semibold text-[#ECEEF2] tracking-tight">设置</h2>

          <div className="text-[12px] text-[#6E7482] inline-flex items-center gap-1.5">
            {autoSaveState === 'saving' ? (
              <>
                <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                <span>正在保存...</span>
              </>
            ) : autoSaveState === 'saved' ? (
              <>
                <Check className="w-3.5 h-3.5 text-emerald-400" />
                <span className="text-emerald-300/90">已自动保存</span>
              </>
            ) : (
              <span>修改自动保存</span>
            )}
          </div>
        </div>

        <nav className="flex items-center gap-2 flex-wrap" role="tablist" aria-label="设置分组">
          {SETTINGS_TABS.map((item) => {
            const Icon = item.icon;
            const active = activeTab === item.id;
            return (
              <button
                key={item.id}
                type="button"
                role="tab"
                aria-selected={active}
                onClick={() => handleSelectTab(item.id)}
                className={`px-3.5 py-1.5 rounded-lg text-[13px] font-medium inline-flex items-center gap-2 transition-colors ${
                  active
                    ? 'bg-[#D4A853]/14 text-[#D4A853] border border-[#D4A853]/30'
                    : 'bg-white/[0.04] hover:bg-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] border border-white/[0.06]'
                }`}
              >
                <Icon className="w-3.5 h-3.5" />
                <span>{item.label}</span>
              </button>
            );
          })}
        </nav>
      </header>

      <div
        className={`flex-1 p-6 max-w-[980px] w-full mx-auto space-y-5 ${
          abCompareActive ? 'pb-36' : 'pb-24'
        }`}
      >
        {/* TAB 1: Accounts & Channels */}
        {activeTab === 'accounts' && (
          <>
            {/* Official Account */}
            <section className="rounded-xl bg-[#121419] border border-white/[0.06] px-5 py-4">
              <div className="flex items-center justify-between gap-4 flex-wrap">
                <div className="space-y-1">
                  <div className="flex items-center gap-2.5">
                    <h3 className="text-[15px] font-semibold text-[#ECEEF2]">官网账号</h3>
                    <span
                      className={`text-[12px] ${
                        siteAuth.loggedIn ? 'text-emerald-300/90' : 'text-[#6E7482]'
                      }`}
                    >
                      {siteAuth.loggedIn ? '已登录' : '未登录'}
                    </span>
                  </div>
                  <p className="text-[12px] text-[#9BA1AE] font-mono tabular-nums">
                    {siteAuth.loggedIn
                      ? `${siteAuth.phoneMasked || '会员用户'} · 校验于 ${formatRelativeTime(siteAuth.checkedAt)}`
                      : '登录后可同步在线目录与网盘链接'}
                  </p>
                </div>

                <div className="flex items-center gap-2 flex-wrap">
                  <button
                    type="button"
                    onClick={() => void handleCheckSiteAuth()}
                    disabled={checkingSite}
                    className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5"
                  >
                    <RefreshCw className={`w-3.5 h-3.5 ${checkingSite ? 'animate-spin' : ''}`} />
                    <span>检测</span>
                  </button>

                  <button
                    type="button"
                    onClick={() => setLoginModalOpen(true)}
                    className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5"
                  >
                    <LogIn className="w-3.5 h-3.5" />
                    <span>{siteAuth.loggedIn ? '切换账号' : '账号密码登录'}</span>
                  </button>

                  <button
                    type="button"
                    onClick={() => void handleSiteWebviewLogin()}
                    disabled={webviewSiteLoading}
                    className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5"
                  >
                    {webviewSiteLoading ? (
                      <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                    ) : (
                      <Globe className="w-3.5 h-3.5 text-[#9BA1AE]" />
                    )}
                    <span>网页登录</span>
                  </button>

                  {siteAuth.loggedIn && (
                    <button
                      type="button"
                      onClick={() => void handleSiteLogout()}
                      disabled={loggingOutSite}
                      className="px-3 py-1.5 rounded-lg bg-rose-500/10 hover:bg-rose-500/20 border border-rose-500/25 text-rose-300 text-[12px] inline-flex items-center gap-1.5"
                    >
                      <LogOut className="w-3.5 h-3.5" />
                      <span>退出</span>
                    </button>
                  )}
                </div>
              </div>
            </section>

            {/* Baidu Netdisk */}
            <section className="rounded-xl bg-[#121419] border border-white/[0.06] px-5 py-4 space-y-4">
              <div className="space-y-0.5">
                <h3 className="text-[15px] font-semibold text-[#ECEEF2]">百度网盘</h3>
                <p className="text-[12px] text-[#9BA1AE]">用于在线专辑转存与分片下载</p>
              </div>
              <BaiduSetupWizard mode="embedded" />
            </section>
          </>
        )}

        {/* TAB 2: Audio & DAC */}
        {activeTab === 'audio' && (
          <>
            <section className="rounded-xl bg-[#121419] border border-white/[0.06] px-5 py-4">
              <div className="flex items-center justify-between gap-4 flex-wrap pb-4 border-b border-white/[0.06]">
                <div className="flex items-baseline gap-3 flex-wrap min-w-0">
                  <h3 className="text-[15px] font-semibold text-[#ECEEF2]">音频输出</h3>
                  <span
                    title={friendlyActiveDeviceName}
                    className="text-[12px] font-mono text-[#6E7482] truncate max-w-[300px]"
                  >
                    {friendlyActiveDeviceName}
                  </span>
                </div>
                <button
                  type="button"
                  onClick={async () => {
                    setRefreshingDevices(true);
                    await loadAudioDevices();
                    setRefreshingDevices(false);
                  }}
                  className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5"
                >
                  <RefreshCw className={`w-3.5 h-3.5 ${refreshingDevices ? 'animate-spin' : ''}`} />
                  <span>刷新设备</span>
                </button>
              </div>

              <div className="divide-y divide-white/[0.06]">
                {/* Offline Saved Audio Device Notice */}
                {isSavedAudioDeviceOffline && (
                  <div className="py-3.5 flex flex-wrap items-center justify-between gap-3">
                    <div className="flex items-center gap-2 text-[12px] text-amber-200 min-w-0">
                      <AlertTriangle className="w-4 h-4 text-amber-400 shrink-0" />
                      <span>
                        已保存设备「{friendlySavedDeviceName}」未连接，播放将回退至系统默认
                      </span>
                    </div>
                    <button
                      type="button"
                      disabled={switchingAudio}
                      onClick={() => void handleAudioDeviceChange('auto')}
                      className="px-3 py-1 rounded-md bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] shrink-0 transition-colors disabled:opacity-50"
                    >
                      切回系统默认
                    </button>
                  </div>
                )}

                {!isSavedAudioDeviceOffline && safeDeviceFallbackReason && (
                  <div className="py-3.5 flex flex-wrap items-center justify-between gap-3">
                    <div className="flex items-center gap-2 text-[12px] text-amber-200 min-w-0">
                      <AlertTriangle className="w-4 h-4 text-amber-400 shrink-0" />
                      <span>{safeDeviceFallbackReason}</span>
                    </div>
                    {savedAudioDeviceId !== 'auto' && (
                      <button
                        type="button"
                        disabled={switchingAudio}
                        onClick={() => void handleAudioDeviceChange('auto')}
                        className="px-3 py-1 rounded-md bg-white/[0.08] hover:bg-white/[0.14] text-amber-100 text-[12px] shrink-0 transition-colors disabled:opacity-50"
                      >
                        切回系统默认
                      </button>
                    )}
                  </div>
                )}

                {/* Audio Output Device Selector + Detected USB DAC Quick Buttons */}
                <div className="py-3.5 space-y-2.5">
                  <label className="block text-[13px] font-medium text-[#ECEEF2]">
                    输出设备
                  </label>
                  <select
                    value={savedAudioDeviceId}
                    disabled={switchingAudio}
                    onChange={(e) => void handleAudioDeviceChange(e.target.value)}
                    className="w-full px-3 py-2 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2]"
                  >
                    <option value="auto">跟随系统默认</option>
                    {isSavedAudioDeviceOffline && (
                      <option value={savedAudioDeviceId}>
                        {friendlySavedDeviceName} · 未连接
                      </option>
                    )}
                    {audioDevices
                      .filter((dev) => dev.id !== 'auto')
                      .map((dev) => (
                        <option key={dev.id} value={dev.id}>
                          {formatFriendlyDeviceName(dev.name) ||
                            (dev.isUsbDac
                              ? '外置 USB DAC'
                              : dev.isDefault
                                ? '系统默认音频设备'
                                : '音频输出设备')}
                          {dev.isUsbDac ? ' · USB DAC' : ''}
                          {dev.isDefault ? ' · 默认' : ''}
                        </option>
                      ))}
                  </select>

                  {usbDacDevices.length > 0 && (
                    <div className="flex flex-wrap items-center gap-2 pt-0.5">
                      <span className="text-[11px] text-[#6E7482]">已识别 USB DAC：</span>
                      {usbDacDevices.map((dev) => {
                        const selected =
                          savedAudioDeviceId === dev.id || activeAudioDevice === dev.id;
                        return (
                          <button
                            key={dev.id}
                            type="button"
                            disabled={switchingAudio}
                            onClick={() => void handleAudioDeviceChange(dev.id)}
                            className={`px-2.5 py-1 rounded-md text-[12px] inline-flex items-center gap-1.5 border transition-colors disabled:opacity-50 ${
                              selected
                                ? 'bg-[#D4A853]/14 border-[#D4A853]/40 text-[#ECEEF2]'
                                : 'bg-[#0C0D10] hover:bg-white/[0.06] border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2]'
                            }`}
                          >
                            <span
                              title={formatFriendlyDeviceName(dev.name) || '外置 USB DAC'}
                              className="truncate max-w-[240px]"
                            >
                              {formatFriendlyDeviceName(dev.name) || '外置 USB DAC'}
                            </span>
                          </button>
                        );
                      })}
                    </div>
                  )}
                </div>

                {/* WASAPI Exclusive Mode */}
                <label className="py-3.5 flex items-center justify-between gap-4 cursor-pointer">
                  <div className="space-y-0.5">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      WASAPI 独占模式
                    </span>
                    <p className="text-[12px] text-[#9BA1AE]">
                      绕过系统混音器，以原生采样率输出
                    </p>
                  </div>
                  <input
                    type="checkbox"
                    checked={draft.wasapiExclusive}
                    disabled={switchingAudio}
                    onChange={(e) => void handleWasapiToggle(e.target.checked)}
                    className="w-4 h-4 accent-[#D4A853] shrink-0"
                  />
                </label>

                {/* Bit-Perfect Mode */}
                <label className="py-3.5 flex items-center justify-between gap-4 cursor-pointer">
                  <div className="space-y-0.5">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      Bit-Perfect 源码直通
                    </span>
                    <p className="text-[12px] text-[#9BA1AE]">
                      锁定 0.0 dB 原始位流输出，跳过软件音量调节
                    </p>
                  </div>
                  <input
                    type="checkbox"
                    checked={draft.bitPerfectMode ?? true}
                    disabled={switchingAudio}
                    onChange={(e) => void handleBitPerfectToggle(e.target.checked)}
                    className="w-4 h-4 accent-[#D4A853] shrink-0"
                  />
                </label>

                {/* USB DAC Auto-Takeover */}
                <label className="py-3.5 flex items-center justify-between gap-4 cursor-pointer">
                  <div className="space-y-0.5">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      接入 USB DAC 自动独占输出
                    </span>
                    <p className="text-[12px] text-[#9BA1AE]">
                      插入外置解码器时自动切换独占与直通
                    </p>
                  </div>
                  <input
                    type="checkbox"
                    checked={draft.autoSwitchUsbDac ?? true}
                    disabled={switchingAudio}
                    onChange={(e) =>
                      void handleAudiophileSettingsChange({ autoSwitchUsbDac: e.target.checked })
                    }
                    className="w-4 h-4 accent-[#D4A853] shrink-0"
                  />
                </label>

                {/* Pause > 3s Auto Release WASAPI Exclusive Lock */}
                <label className="py-3.5 flex items-center justify-between gap-4 cursor-pointer">
                  <div className="space-y-0.5">
                    <div className="flex items-center gap-2 flex-wrap">
                      <span className="text-[13px] font-medium text-[#ECEEF2]">
                        暂停超 3 秒释放独占锁
                      </span>
                      {wasapiExclusive && idleExclusiveReleased && (
                        <span className="text-[11px] font-mono text-emerald-300/90">
                          已释放
                        </span>
                      )}
                    </div>
                    <p className="text-[12px] text-[#9BA1AE]">
                      暂停时释放声卡占用，继续播放自动恢复
                    </p>
                  </div>
                  <input
                    type="checkbox"
                    checked={releaseExclusiveOnPause}
                    disabled={switchingAudio}
                    onChange={(e) => void handleReleaseExclusiveOnPauseToggle(e.target.checked)}
                    className="w-4 h-4 accent-[#D4A853] shrink-0"
                  />
                </label>

                {/* RAM Memory Playback Preload */}
                <div className="py-3.5 space-y-2.5">
                  <div className="flex items-center justify-between gap-2 flex-wrap">
                    <div className="space-y-0.5">
                      <span className="block text-[13px] font-medium text-[#ECEEF2]">
                        内存播放预载
                      </span>
                      <p className="text-[12px] text-[#9BA1AE]">
                        播放前将音轨载入内存，减少磁盘读取
                      </p>
                    </div>
                    <span className="text-[12px] font-mono tabular-nums text-[#6E7482]">
                      {ramPreloadMaxMb === 0 ? '已关闭' : `上限 ${ramPreloadMaxMb} MB`}
                    </span>
                  </div>

                  <div className="grid grid-cols-2 sm:grid-cols-4 gap-2">
                    {RAM_PRELOAD_OPTIONS.map((opt) => {
                      const active = ramPreloadMaxMb === opt.value;
                      return (
                        <button
                          key={opt.value}
                          type="button"
                          disabled={switchingAudio}
                          onClick={() => void handleRamPreloadChange(opt.value)}
                          className={`py-1.5 px-2.5 rounded-md font-mono tabular-nums text-[12px] font-medium border transition-colors disabled:opacity-50 ${
                            active
                              ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                              : 'bg-[#0C0D10] hover:bg-white/[0.06] border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2]'
                          }`}
                        >
                          {opt.label}
                        </button>
                      );
                    })}
                  </div>
                </div>

                {/* Anti-Pop Zero-Frame Drain */}
                <label className="py-3.5 flex items-center justify-between gap-4 cursor-pointer">
                  <div className="space-y-0.5">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      跨采样率切歌防爆音
                    </span>
                    <p className="text-[12px] text-[#9BA1AE]">
                      切换采样率前排空零电平帧，防止继电器异响
                    </p>
                  </div>
                  <input
                    type="checkbox"
                    checked={draft.antiPopDrainEnabled ?? true}
                    onChange={(e) =>
                      void commitSettingsImmediate({
                        ...draft,
                        antiPopDrainEnabled: e.target.checked,
                      })
                    }
                    className="w-4 h-4 accent-[#D4A853] shrink-0"
                  />
                </label>

                {/* DSD Output Mode */}
                <div className="py-3.5 space-y-2.5">
                  <div className="flex items-center justify-between gap-2 flex-wrap">
                    <span className="text-[13px] font-medium text-[#ECEEF2]">DSD 输出方式</span>
                    <span className="text-[12px] font-mono text-[#6E7482]">
                      {dsdOutputMode === 'native' ? 'DoP v1.1 原生输出' : 'SOXR PCM'}
                    </span>
                  </div>

                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
                    <button
                      type="button"
                      disabled={switchingAudio}
                      onClick={() => void handleDsdOutputModeChange('pcm')}
                      className={`p-3 rounded-lg border text-left transition-colors disabled:opacity-50 ${
                        dsdOutputMode === 'pcm'
                          ? 'bg-[#D4A853]/12 border-[#D4A853]/40 text-[#ECEEF2]'
                          : 'bg-[#0C0D10] hover:bg-white/[0.04] border-white/[0.07] text-[#9BA1AE]'
                      }`}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-[13px] font-medium text-[#ECEEF2]">
                          SOXR 线性相位 PCM
                        </span>
                        {dsdOutputMode === 'pcm' && (
                          <Check className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                        )}
                      </div>
                      <p className="text-[12px] text-[#9BA1AE] mt-1">
                        转换为高采样率 PCM，兼容所有设备
                      </p>
                    </button>

                    <button
                      type="button"
                      disabled={switchingAudio}
                      onClick={() => void handleDsdOutputModeChange('native')}
                      className={`p-3 rounded-lg border text-left transition-colors disabled:opacity-50 ${
                        dsdOutputMode === 'native'
                          ? 'bg-[#D4A853]/12 border-[#D4A853]/40 text-[#ECEEF2]'
                          : 'bg-[#0C0D10] hover:bg-white/[0.04] border-white/[0.07] text-[#9BA1AE]'
                      }`}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-[13px] font-medium text-[#ECEEF2]">
                          DoP v1.1 原生输出
                        </span>
                        {dsdOutputMode === 'native' && (
                          <Check className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                        )}
                      </div>
                      <p className="text-[12px] text-[#9BA1AE] mt-1">
                        封装 1-bit DSD 位流直送硬件解码器
                      </p>
                    </button>
                  </div>

                  <p className="text-[11px] text-[#6E7482]">
                    仅在独占直通下启用 DoP，共享模式自动转 PCM
                  </p>
                </div>

                {/* DAC Clock Lock Delay & DSD Target Sample Rate */}
                <div className="pt-3.5 grid grid-cols-1 md:grid-cols-2 gap-4">
                  <div className="space-y-1.5">
                    <label className="block text-[13px] font-medium text-[#ECEEF2]">
                      DAC 时钟锁定静音
                    </label>
                    <select
                      value={draft.dacLockDelayMs ?? 150}
                      disabled={switchingAudio}
                      onChange={(e) =>
                        void handleAudiophileSettingsChange({
                          dacLockDelayMs: Number(e.target.value),
                        })
                      }
                      className="w-full px-3 py-1.5 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono tabular-nums text-[#ECEEF2]"
                    >
                      <option value={0}>0 ms</option>
                      <option value={150}>150 ms</option>
                      <option value={300}>300 ms</option>
                      <option value={500}>500 ms</option>
                    </select>
                  </div>

                  <div className="space-y-1.5">
                    <label className="block text-[13px] font-medium text-[#ECEEF2]">
                      DSD 转 PCM 采样率
                    </label>
                    <select
                      value={draft.dsdTargetSampleRate ?? 176400}
                      disabled={switchingAudio}
                      onChange={(e) =>
                        void handleAudiophileSettingsChange({
                          dsdTargetSampleRate: Number(e.target.value),
                        })
                      }
                      className="w-full px-3 py-1.5 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono tabular-nums text-[#ECEEF2]"
                    >
                      <option value={88200}>88.2 kHz</option>
                      <option value={176400}>176.4 kHz</option>
                      <option value={352800}>352.8 kHz</option>
                    </select>
                  </div>
                </div>
              </div>
            </section>

            {/* Hardware Media Keys & Background Playback */}
            <section className="rounded-xl bg-[#121419] border border-white/[0.06] px-5 py-4">
              <div className="pb-3.5 border-b border-white/[0.06]">
                <h3 className="text-[15px] font-semibold text-[#ECEEF2]">系统控制与后台播放</h3>
              </div>

              <div className="divide-y divide-white/[0.06]">
                <label className="py-3.5 flex items-center justify-between gap-4 cursor-pointer">
                  <div className="space-y-0.5">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      全局多媒体快捷键
                    </span>
                    <p className="text-[12px] text-[#9BA1AE]">后台响应键盘与线控播放控制</p>
                  </div>
                  <input
                    type="checkbox"
                    checked={draft.mediaKeysEnabled ?? true}
                    disabled={togglingMediaKeys}
                    onChange={(e) => void handleMediaKeysToggle(e.target.checked)}
                    className="w-4 h-4 accent-[#D4A853] shrink-0"
                  />
                </label>

                <label className="pt-3.5 flex items-center justify-between gap-4 cursor-pointer">
                  <div className="space-y-0.5">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      关闭窗口时最小化到系统托盘
                    </span>
                    <p className="text-[12px] text-[#9BA1AE]">
                      隐藏主窗口并保持后台播放与下载任务
                    </p>
                  </div>
                  <input
                    type="checkbox"
                    checked={draft.closeToBackground ?? false}
                    onChange={(e) =>
                      void commitSettingsImmediate({
                        ...draft,
                        closeToBackground: e.target.checked,
                      })
                    }
                    className="w-4 h-4 accent-[#D4A853] shrink-0"
                  />
                </label>
              </div>
            </section>
          </>
        )}

        {/* TAB 3: Library & Storage */}
        {activeTab === 'storage' && (
          <>
            {/* Local Library & Covers */}
            <section className="rounded-xl bg-[#121419] border border-white/[0.06] px-5 py-4">
              <div className="flex items-center justify-between gap-4 flex-wrap pb-3.5 border-b border-white/[0.06]">
                <h3 className="text-[15px] font-semibold text-[#ECEEF2]">曲库与专辑封面</h3>

                <button
                  type="button"
                  onClick={() => void handleManualBackfillCovers()}
                  disabled={fetchingCovers || Boolean(coverAutoProgress?.running)}
                  className="px-3.5 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  {fetchingCovers || coverAutoProgress?.running ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                  ) : (
                    <ImageIcon className="w-3.5 h-3.5 text-[#D4A853]" />
                  )}
                  <span className="tabular-nums">
                    {coverAutoProgress?.running
                      ? `补全封面 ${coverAutoProgress.done}/${coverAutoProgress.total}...`
                      : '扫描补全缺失封面'}
                  </span>
                </button>
              </div>

              <div className="divide-y divide-white/[0.06]">
                <label className="py-3.5 flex items-center justify-between gap-4 cursor-pointer">
                  <div className="space-y-0.5">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      自动补全缺失封面
                    </span>
                    <span className="block text-[12px] text-[#9BA1AE]">
                      启动时从内嵌标签与在线曲库补全封面
                    </span>
                  </div>
                  <input
                    type="checkbox"
                    checked={draft.autoFetchOnlineCovers !== false}
                    onChange={(e) =>
                      void commitSettingsImmediate({
                        ...draft,
                        autoFetchOnlineCovers: e.target.checked,
                      })
                    }
                    className="w-4 h-4 accent-[#D4A853] shrink-0"
                  />
                </label>

                <label className="py-3.5 flex items-center justify-between gap-4 cursor-pointer">
                  <div className="space-y-0.5">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      自动匹配在线歌词
                    </span>
                    <span className="block text-[12px] text-[#9BA1AE]">
                      本地无歌词时异步匹配同步歌词
                    </span>
                  </div>
                  <input
                    type="checkbox"
                    checked={draft.autoMatchOnlineLyrics !== false}
                    onChange={(e) =>
                      void commitSettingsImmediate({
                        ...draft,
                        autoMatchOnlineLyrics: e.target.checked,
                      })
                    }
                    className="w-4 h-4 accent-[#D4A853] shrink-0"
                  />
                </label>

                {/* Music Library Directories & Live Health Telemetry */}
                <div className="pt-3.5 space-y-3">
                  <div className="flex items-center justify-between gap-2 flex-wrap">
                    <div className="flex items-baseline gap-2">
                      <span className="text-[13px] font-medium text-[#ECEEF2]">音乐库目录</span>
                      <span className="text-[12px] font-mono tabular-nums text-[#6E7482]">
                        {1 + (draft.extraLibraryDirs ?? []).length} 个
                      </span>
                    </div>

                    <div className="flex items-center gap-2 flex-wrap">
                      <button
                        type="button"
                        onClick={() => void refreshRootsHealth()}
                        disabled={rootsHealthLoading}
                        className="px-2.5 py-1 rounded-lg bg-white/[0.04] hover:bg-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] border border-white/[0.07] text-[12px] inline-flex items-center gap-1 transition-colors disabled:opacity-50"
                        title="刷新所有音乐目录在线状态与容量统计"
                      >
                        <RefreshCw
                          className={`w-3 h-3 ${rootsHealthLoading ? 'animate-spin text-[#D4A853]' : ''}`}
                        />
                        <span>刷新状态</span>
                      </button>

                      <button
                        type="button"
                        onClick={() => void handleAddExtraDir()}
                        className="px-2.5 py-1 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1 transition-colors"
                      >
                        <Plus className="w-3.5 h-3.5 text-[#D4A853]" />
                        <span>添加目录</span>
                      </button>
                    </div>
                  </div>

                  {offlineExtraDirs.length > 0 && (
                    <div className="rounded-lg bg-rose-500/[0.08] border border-rose-500/25 px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-3">
                      <div className="flex items-center gap-2 text-[12px] text-rose-200 min-w-0">
                        <AlertTriangle className="w-4 h-4 text-rose-400 shrink-0" />
                        <span className="tabular-nums">
                          {offlineExtraDirs.length} 个扩展目录离线或不存在
                        </span>
                      </div>

                      <div className="flex items-center gap-3 flex-wrap">
                        <label className="inline-flex items-center gap-1.5 text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] cursor-pointer select-none">
                          <input
                            type="checkbox"
                            checked={pruneOnCleanOffline}
                            onChange={(e) => setPruneOnCleanOffline(e.target.checked)}
                            className="w-3.5 h-3.5 accent-[#D4A853]"
                          />
                          <span>同步清理失效索引</span>
                        </label>

                        <button
                          type="button"
                          disabled={cleaningOfflineDirs || pruningLibrary}
                          onClick={() => void handleRemoveOfflineExtraDirs()}
                          className="px-3 py-1 rounded-md bg-rose-500/15 hover:bg-rose-500/25 border border-rose-500/35 text-rose-200 font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                        >
                          {cleaningOfflineDirs || pruningLibrary ? (
                            <Loader2 className="w-3.5 h-3.5 animate-spin" />
                          ) : (
                            <Trash2 className="w-3.5 h-3.5" />
                          )}
                          <span>移除离线目录</span>
                        </button>
                      </div>
                    </div>
                  )}

                  <div className="divide-y divide-white/[0.06] border-t border-white/[0.06]">
                    {directoryHealthRows.map((row) => {
                      const isUnconfigured = Boolean(row.unconfigured);
                      const health = row.health;
                      const isOnline = health ? health.online : false;
                      const isOffline = !isUnconfigured && health !== null && !health.online;
                      const openDisabled =
                        isUnconfigured || !row.path || (health !== null && !isOnline);

                      return (
                        <div
                          key={row.key}
                          className="py-3 flex flex-col sm:flex-row sm:items-center justify-between gap-2.5"
                        >
                          <div className="min-w-0 flex-1 space-y-1">
                            <div className="flex items-center gap-2 flex-wrap text-[12px]">
                              <span
                                className={
                                  row.isDefault
                                    ? 'font-medium text-[#D4A853]'
                                    : 'text-[#9BA1AE]'
                                }
                              >
                                {row.isDefault ? '默认主库' : '扩展目录'}
                              </span>

                              <span className="text-[#6E7482]">·</span>

                              {isUnconfigured ? (
                                <span className="text-amber-300">未配置</span>
                              ) : health ? (
                                health.online ? (
                                  <span className="text-emerald-300/90 inline-flex items-center gap-1">
                                    <span className="w-1.5 h-1.5 rounded-full bg-emerald-400" />
                                    <span>在线</span>
                                  </span>
                                ) : (
                                  <span className="text-rose-300 inline-flex items-center gap-1">
                                    <span className="w-1.5 h-1.5 rounded-full bg-rose-400" />
                                    <span>离线</span>
                                  </span>
                                )
                              ) : rootsHealthLoading ? (
                                <span className="text-[#6E7482]">检测中</span>
                              ) : null}

                              {health && (
                                <>
                                  <span className="text-[#6E7482]">·</span>
                                  <span className="font-mono tabular-nums text-[#9BA1AE]">
                                    {health.albumCount} 专 · {health.trackCount} 曲 ·{' '}
                                    {formatBytes(health.totalBytes)}
                                  </span>
                                </>
                              )}
                            </div>

                            <p
                              className={`text-[12px] font-mono truncate ${
                                isUnconfigured
                                  ? 'text-[#6E7482]'
                                  : isOffline
                                    ? 'text-rose-200/90'
                                    : 'text-[#ECEEF2]'
                              }`}
                              title={row.path || undefined}
                            >
                              {isUnconfigured ? '尚未设置默认下载目录' : row.path}
                            </p>
                          </div>

                          <div className="flex items-center gap-1.5 shrink-0 self-end sm:self-center">
                            {isUnconfigured ? (
                              <button
                                type="button"
                                onClick={() => void handlePickDownloadDir()}
                                className="px-2.5 py-1 rounded-md bg-[#D4A853]/14 hover:bg-[#D4A853]/22 border border-[#D4A853]/30 text-[#D4A853] text-[12px] font-medium inline-flex items-center gap-1 transition-colors"
                              >
                                <FolderOpen className="w-3.5 h-3.5" />
                                <span>选择目录</span>
                              </button>
                            ) : (
                              <button
                                type="button"
                                disabled={openDisabled}
                                onClick={() => void handleOpenRootFolder(row.path)}
                                title={
                                  openDisabled
                                    ? '目录离线，无法打开'
                                    : '在资源管理器中打开目录'
                                }
                                className="px-2.5 py-1 rounded-md bg-white/[0.04] hover:bg-white/[0.08] border border-white/[0.08] text-[#ECEEF2] text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 disabled:pointer-events-none"
                              >
                                <FolderOpen className="w-3.5 h-3.5 text-[#D4A853]" />
                                <span>打开目录</span>
                              </button>
                            )}

                            {!row.isDefault && (
                              <button
                                type="button"
                                onClick={() => void handleRemoveExtraDir(row.rawSettingPath)}
                                className="p-1.5 rounded-md bg-white/[0.04] hover:bg-rose-500/15 border border-white/[0.07] hover:border-rose-500/30 text-[#6E7482] hover:text-rose-300 transition-colors"
                                title="移除此扩展目录"
                              >
                                <Trash2 className="w-3.5 h-3.5" />
                              </button>
                            )}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                </div>
              </div>
            </section>

            {/* Download & Archive Preferences */}
            <section className="rounded-xl bg-[#121419] border border-white/[0.06] px-5 py-4">
              <div className="pb-3.5 border-b border-white/[0.06]">
                <h3 className="text-[15px] font-semibold text-[#ECEEF2]">下载与解压</h3>
              </div>

              <div className="divide-y divide-white/[0.06]">
                {/* Default Download Folder */}
                <div className="py-3.5 space-y-1.5">
                  <label className="block text-[13px] font-medium text-[#ECEEF2]">
                    默认下载目录
                  </label>
                  <div className="flex gap-2">
                    <input
                      type="text"
                      value={draft.defaultDownloadDir}
                      onChange={(e) => {
                        const val = e.target.value;
                        updateDraftDebounced((d) => ({ ...d, defaultDownloadDir: val }));
                      }}
                      placeholder="例如 D:\Music\HiResDesk"
                      className="flex-1 min-w-0 px-3 py-2 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono text-[#ECEEF2]"
                    />
                    <button
                      type="button"
                      onClick={() => void handlePickDownloadDir()}
                      className="px-3.5 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5 shrink-0"
                    >
                      <FolderOpen className="w-3.5 h-3.5 text-[#D4A853]" />
                      <span>选择文件夹</span>
                    </button>
                  </div>
                </div>

                {/* Folder Naming Template */}
                <div className="py-3.5 space-y-2">
                  <div className="flex items-center justify-between flex-wrap gap-2">
                    <label className="text-[13px] font-medium text-[#ECEEF2]">
                      文件夹命名模板
                    </label>
                    <div className="flex items-center gap-1.5">
                      <span className="text-[11px] text-[#6E7482]">变量：</span>
                      {TEMPLATE_TOKENS.map((tok) => (
                        <button
                          key={tok}
                          type="button"
                          onClick={() =>
                            void commitSettingsImmediate({
                              ...draft,
                              folderTemplate: `${draft.folderTemplate}${draft.folderTemplate ? ' ' : ''}${tok}`,
                            })
                          }
                          className="px-1.5 py-0.5 rounded bg-white/[0.05] hover:bg-[#D4A853]/15 text-[11px] font-mono text-[#9BA1AE] hover:text-[#D4A853] border border-white/[0.07]"
                        >
                          {tok}
                        </button>
                      ))}
                    </div>
                  </div>
                  <input
                    type="text"
                    value={draft.folderTemplate}
                    onChange={(e) => {
                      const val = e.target.value;
                      updateDraftDebounced((d) => ({ ...d, folderTemplate: val }));
                    }}
                    placeholder="{artist} - {album} [{format}]"
                    className="w-full px-3 py-2 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono text-[#ECEEF2]"
                  />
                  <div className="flex items-center gap-2 text-[12px] min-w-0">
                    <span className="text-[#6E7482] shrink-0">预览：</span>
                    <span
                      title={`${draft.defaultDownloadDir ? `${draft.defaultDownloadDir}\\` : ''}${previewFolder}`}
                      className="font-mono text-[#9BA1AE] truncate"
                    >
                      {draft.defaultDownloadDir ? `${draft.defaultDownloadDir}\\` : ''}
                      {previewFolder}
                    </span>
                  </div>
                </div>

                {/* Concurrency & Sync Interval */}
                <div className="py-3.5 grid grid-cols-1 md:grid-cols-2 gap-4">
                  <div className="space-y-1.5">
                    <label className="block text-[13px] font-medium text-[#ECEEF2]">
                      同时下载任务数
                    </label>
                    <div className="flex items-center gap-2">
                      {[1, 2, 3].map((n) => (
                        <button
                          key={n}
                          type="button"
                          onClick={() =>
                            void commitSettingsImmediate({ ...draft, maxConcurrentDownloads: n })
                          }
                          className={`flex-1 py-1.5 rounded-md font-mono tabular-nums text-[12px] font-medium border transition-colors ${
                            draft.maxConcurrentDownloads === n
                              ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                              : 'bg-[#0C0D10] hover:bg-white/[0.06] border-white/[0.07] text-[#9BA1AE]'
                          }`}
                        >
                          {n}
                        </button>
                      ))}
                    </div>
                  </div>

                  <div className="space-y-1.5">
                    <label className="block text-[13px] font-medium text-[#ECEEF2]">
                      在线目录刷新间隔
                    </label>
                    <select
                      value={draft.syncIntervalMinutes}
                      onChange={(e) =>
                        void commitSettingsImmediate({
                          ...draft,
                          syncIntervalMinutes: Number(e.target.value),
                        })
                      }
                      className="w-full px-3 py-1.5 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] tabular-nums text-[#ECEEF2]"
                    >
                      <option value={15}>每 15 分钟</option>
                      <option value={30}>每 30 分钟</option>
                      <option value={60}>每 60 分钟</option>
                      <option value={0}>仅手动刷新</option>
                    </select>
                  </div>
                </div>

                {/* Cleanup Toggles */}
                <label className="py-3.5 flex items-center justify-between gap-4 cursor-pointer">
                  <div className="space-y-0.5">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      解压后清理本地压缩包
                    </span>
                    <span className="block text-[12px] text-[#9BA1AE]">
                      提取音频文件后自动删除原压缩包
                    </span>
                  </div>
                  <input
                    type="checkbox"
                    checked={draft.autoDeleteArchives}
                    onChange={(e) =>
                      void commitSettingsImmediate({
                        ...draft,
                        autoDeleteArchives: e.target.checked,
                      })
                    }
                    className="w-4 h-4 accent-[#D4A853] shrink-0"
                  />
                </label>

                <label className="pt-3.5 flex items-center justify-between gap-4 cursor-pointer">
                  <div className="space-y-0.5">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      下载后清理网盘临时文件
                    </span>
                    <span className="block text-[12px] text-[#9BA1AE]">
                      下载完成后删除网盘中转目录文件
                    </span>
                  </div>
                  <input
                    type="checkbox"
                    checked={draft.autoCleanCloudTemp}
                    onChange={(e) =>
                      void commitSettingsImmediate({
                        ...draft,
                        autoCleanCloudTemp: e.target.checked,
                      })
                    }
                    className="w-4 h-4 accent-[#D4A853] shrink-0"
                  />
                </label>
              </div>
            </section>

            {/* Portable Player & Storage */}
            <section className="rounded-xl bg-[#121419] border border-white/[0.06] px-5 py-4">
              <div className="flex items-center justify-between gap-4 flex-wrap pb-3.5 border-b border-white/[0.06]">
                <div className="flex items-baseline gap-3 flex-wrap min-w-0">
                  <h3 className="text-[15px] font-semibold text-[#ECEEF2]">随身播放器与存储卡</h3>
                  <span
                    title={dapSnapshot.device?.name}
                    className={`text-[12px] truncate max-w-[260px] ${
                      dapSnapshot.device?.connected ? 'text-emerald-300/90' : 'text-[#6E7482]'
                    }`}
                  >
                    {dapSnapshot.device?.connected
                      ? `已连接 · ${dapSnapshot.device.name}`
                      : '未连接'}
                  </span>
                </div>

                <button
                  type="button"
                  onClick={() => setWorkspace('dap')}
                  className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors"
                >
                  <Smartphone className="w-3.5 h-3.5 text-[#D4A853]" />
                  <span>打开播放器页</span>
                </button>
              </div>

              <div className="divide-y divide-white/[0.06]">
                <label className="py-3.5 flex items-center justify-between gap-4 cursor-pointer">
                  <div className="space-y-0.5">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      下载完成后自动同步至播放器
                    </span>
                    <span className="block text-[12px] text-[#9BA1AE]">
                      播放器在线时自动将新入库专辑同步至默认存储
                    </span>
                  </div>
                  <input
                    type="checkbox"
                    checked={Boolean(draft.autoSyncDownloadsToDap)}
                    onChange={(e) =>
                      void commitSettingsImmediate({
                        ...draft,
                        autoSyncDownloadsToDap: e.target.checked,
                      })
                    }
                    className="w-4 h-4 accent-[#D4A853] shrink-0"
                  />
                </label>

                <div className="py-3.5 space-y-1.5">
                  <label className="block text-[13px] font-medium text-[#ECEEF2]">
                    播放器默认音乐目录
                  </label>
                  <input
                    type="text"
                    value={draft.dapTargetRootDir ?? 'Music'}
                    onChange={(e) => {
                      const val = e.target.value;
                      updateDraftDebounced((d) => ({ ...d, dapTargetRootDir: val }));
                    }}
                    placeholder="Music"
                    className="w-full px-3 py-1.5 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono text-[#ECEEF2]"
                  />
                </div>

                {/* Player Playback Cache Stats & Cleanup */}
                <div className="py-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-3">
                  <div className="space-y-1.5 min-w-0 flex-1">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      播放器播放缓存
                    </span>
                    <p className="text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                      {dapCacheStats
                        ? `${cacheFiles} 个文件 · ${formatBytes(cacheBytes)} / 2 GB`
                        : '正在读取缓存占用...'}
                    </p>
                    <div className="h-1 w-full max-w-[320px] rounded-full bg-white/[0.06] overflow-hidden">
                      <div
                        className="h-full rounded-full bg-[#D4A853] transition-all"
                        style={{ width: `${cacheBytes > 0 ? Math.max(2, cachePct) : 0}%` }}
                      />
                    </div>
                  </div>

                  <button
                    type="button"
                    disabled={clearingCache || cacheFiles === 0}
                    onClick={() => void handleClearDapCache()}
                    className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45 shrink-0 self-start sm:self-center"
                  >
                    {clearingCache ? (
                      <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                    ) : (
                      <Trash2 className="w-3.5 h-3.5 text-[#9BA1AE]" />
                    )}
                    <span>清理播放缓存</span>
                  </button>
                </div>

                {/* Custom TF Card / Directory Bindings Manager */}
                <div className="pt-3.5 space-y-2.5">
                  <div className="flex items-center justify-between gap-2 flex-wrap">
                    <div className="flex items-baseline gap-2">
                      <span className="text-[13px] font-medium text-[#ECEEF2]">
                        TF 存储卡与自定义目录
                      </span>
                      <span className="text-[12px] font-mono tabular-nums text-[#6E7482]">
                        {(draft.dapCustomRoots ?? []).length} 个
                      </span>
                    </div>
                    <button
                      type="button"
                      onClick={() => void handleBindDapRootInSettings()}
                      className="px-2.5 py-1 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1"
                    >
                      <Plus className="w-3.5 h-3.5 text-[#D4A853]" />
                      <span>绑定目录</span>
                    </button>
                  </div>

                  {(draft.dapCustomRoots ?? []).length === 0 ? (
                    <p className="text-[12px] text-[#6E7482]">
                      未绑定自定义目录，MTP 播放器与读卡器将自动识别
                    </p>
                  ) : (
                    <div className="divide-y divide-white/[0.06] border-t border-white/[0.06]">
                      {(draft.dapCustomRoots ?? []).map((root) => (
                        <div
                          key={root}
                          className="py-2.5 flex items-center justify-between gap-2"
                        >
                          <span
                            title={root}
                            className="text-[12px] font-mono text-[#ECEEF2] truncate min-w-0 flex-1"
                          >
                            {root}
                          </span>
                          <button
                            type="button"
                            onClick={() => void unbindDapCustomFolder(root)}
                            className="px-2 py-1 rounded bg-rose-500/10 hover:bg-rose-500/20 text-rose-300 text-[11px] inline-flex items-center gap-1 shrink-0 transition-colors"
                            title="解除绑定"
                          >
                            <Unlink className="w-3 h-3" />
                            <span>解除绑定</span>
                          </button>
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              </div>
            </section>

            {/* Desktop Home LAN Media Sharing */}
            <section className="rounded-xl bg-[#121419] border border-white/[0.06] px-5 py-4">
              <div className="flex items-center justify-between gap-4 flex-wrap pb-3.5 border-b border-white/[0.06]">
                <div className="flex items-center gap-2.5 flex-wrap min-w-0">
                  <Wifi
                    className={`w-4 h-4 shrink-0 ${
                      pcLanRunning ? 'text-[#D4A853]' : 'text-[#6E7482]'
                    }`}
                  />
                  <h3 className="text-[15px] font-semibold text-[#ECEEF2]">家庭局域网共享</h3>
                  <span
                    className={`text-[12px] ${
                      pcLanRunning
                        ? 'text-emerald-300/90'
                        : pcLanEnabled && !pcLanStatus?.error
                          ? 'text-[#D4A853]'
                          : 'text-[#6E7482]'
                    }`}
                  >
                    {pcLanRunning
                      ? '运行中'
                      : pcLanEnabled && !pcLanStatus?.error
                        ? '启动中'
                        : '未开启'}
                  </span>
                </div>

                <div className="flex items-center gap-2.5 shrink-0">
                  {pcLanBusy && (
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                  )}
                  <button
                    type="button"
                    role="switch"
                    aria-checked={pcLanEnabled}
                    aria-label="开关家庭局域网共享"
                    disabled={pcLanBusy}
                    onClick={() => void setPcLanShareEnabled(!pcLanEnabled)}
                    className={`relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition-colors disabled:opacity-50 ${
                      pcLanEnabled
                        ? 'bg-[#D4A853] border-[#D4A853]'
                        : 'bg-white/[0.08] border-white/[0.12] hover:border-white/[0.2]'
                    }`}
                  >
                    <span
                      className={`inline-block h-3.5 w-3.5 rounded-full transition-transform ${
                        pcLanEnabled
                          ? 'translate-x-[18px] bg-[#111215]'
                          : 'translate-x-[2px] bg-[#9BA1AE]'
                      }`}
                    />
                  </button>
                </div>
              </div>

              {pcLanStatus?.error && (
                <p className="pt-3 text-[12px] text-rose-300">{pcLanStatus.error}</p>
              )}

              {pcLanRunning || (pcLanEnabled && pcLanStatus) ? (
                <div className="divide-y divide-white/[0.06]">
                  <div className="py-3.5 flex flex-wrap items-center justify-between gap-3">
                    <div className="space-y-0.5 min-w-0">
                      <span className="block text-[13px] font-medium text-[#ECEEF2]">
                        服务地址
                      </span>
                      <span className="block text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                        {pcLanStatus?.albumCount ?? 0} 张专辑 · {pcLanStatus?.trackCount ?? 0} 首曲目
                      </span>
                    </div>

                    <div className="flex items-center gap-2 shrink-0">
                      <span className="text-[13px] font-mono tabular-nums text-[#ECEEF2]">
                        {pcLanAddress || `等待局域网地址:${pcLanPort}`}
                      </span>
                      <button
                        type="button"
                        disabled={!pcLanAddress}
                        onClick={() => void handleCopyPcLanAddress(pcLanAddress)}
                        className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-40"
                      >
                        {copiedPcLanAddr ? (
                          <Check className="w-3.5 h-3.5 text-emerald-400" />
                        ) : (
                          <Copy className="w-3.5 h-3.5 text-[#9BA1AE]" />
                        )}
                        <span>{copiedPcLanAddr ? '已复制' : '复制'}</span>
                      </button>
                    </div>
                  </div>

                  <div className="pt-3.5 flex flex-wrap items-center justify-between gap-3">
                    <div className="space-y-0.5">
                      <span className="block text-[13px] font-medium text-[#ECEEF2]">
                        配对码
                      </span>
                      <span className="block text-[12px] text-[#9BA1AE]">
                        便携播放器连接时输入此 4 位配对码
                      </span>
                    </div>

                    <div className="flex items-center gap-3 shrink-0">
                      <span className="text-[15px] font-mono font-semibold tabular-nums tracking-widest text-[#D4A853]">
                        {pcLanStatus?.pin || '----'}
                      </span>
                      <button
                        type="button"
                        disabled={pcLanBusy}
                        onClick={() => void regeneratePcLanPin()}
                        className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                      >
                        <RefreshCw
                          className={`w-3.5 h-3.5 text-[#D4A853] ${pcLanBusy ? 'animate-spin' : ''}`}
                        />
                        <span>刷新配对码</span>
                      </button>
                    </div>
                  </div>
                </div>
              ) : (
                <p className="pt-3.5 text-[12px] text-[#9BA1AE]">
                  开启后，局域网内便携播放器可直接浏览并直拉本机曲库
                </p>
              )}
            </section>

            {/* Cross-Platform Collection Journal & Portable Snapshot */}
            <section className="rounded-xl bg-[#121419] border border-white/[0.07] px-5 py-4 space-y-3.5">
              <div className="space-y-1">
                <div className="flex items-center justify-between gap-3 flex-wrap">
                  <h3 className="text-[15px] font-semibold text-[#ECEEF2]">
                    跨平台典藏日志与便携快照
                  </h3>
                  {isLanDapConnected && dapDevice && (
                    <span
                      title={dapDevice.name}
                      className="text-[12px] text-emerald-300/90 truncate max-w-[260px]"
                    >
                      已连接 · {dapDevice.name}
                    </span>
                  )}
                </div>
                <p className="text-[12px] text-[#9BA1AE]">
                  合并收藏、歌单、播放次数与歌词时间轴偏移，不包含账号凭据或配对码
                </p>
              </div>

              <div className="flex flex-wrap items-center gap-2.5">
                <button
                  type="button"
                  onClick={() => void handleExportJournalSnapshot()}
                  disabled={exportingJournal || importingJournal}
                  className="px-3.5 py-2 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  {exportingJournal ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin" />
                  ) : (
                    <Download className="w-3.5 h-3.5" />
                  )}
                  <span>{exportingJournal ? '正在导出...' : '导出 .hiressnap.json'}</span>
                </button>

                <button
                  type="button"
                  onClick={() => void handleImportJournalSnapshot()}
                  disabled={exportingJournal || importingJournal}
                  className="px-3.5 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.07] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  {importingJournal ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                  ) : (
                    <Upload className="w-3.5 h-3.5 text-[#D4A853]" />
                  )}
                  <span>{importingJournal ? '正在导入...' : '导入 .hiressnap.json'}</span>
                </button>

                {isLanDapConnected && dapDevice && (
                  <button
                    type="button"
                    onClick={() => void handleSyncDapJournal()}
                    disabled={journalSyncing}
                    className="px-3.5 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.07] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                  >
                    {journalSyncing ? (
                      <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                    ) : (
                      <RefreshCw className="w-3.5 h-3.5 text-[#D4A853]" />
                    )}
                    <span>{journalSyncing ? '同步中...' : '与无线播放器同步日志'}</span>
                  </button>
                )}
              </div>
            </section>

            {/* External Optical Drive & Lossless Ripping Preferences */}
            <section className="rounded-xl bg-[#121419] border border-white/[0.06] px-5 py-4">
              <div className="flex items-center justify-between gap-4 flex-wrap pb-3.5 border-b border-white/[0.06]">
                <div className="flex items-baseline gap-3 flex-wrap min-w-0">
                  <h3 className="text-[15px] font-semibold text-[#ECEEF2]">光驱与抓轨</h3>
                  <span
                    title={opticalDriveLabel || undefined}
                    className={`text-[12px] font-mono truncate max-w-[260px] ${
                      opticalDriveCount > 0 ? 'text-emerald-300/90' : 'text-[#6E7482]'
                    }`}
                  >
                    {opticalDriveCount > 0
                      ? `已就绪${opticalDriveLabel ? ` · ${opticalDriveLabel}` : ''}`
                      : '未检测到光驱'}
                  </span>
                </div>

                <button
                  type="button"
                  onClick={() => setWorkspace('optical')}
                  className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors"
                >
                  <Disc3 className="w-3.5 h-3.5 text-[#D4A853]" />
                  <span>打开光驱页</span>
                </button>
              </div>

              <div className="divide-y divide-white/[0.06]">
                {/* Auto-Action on Disc Insertion */}
                <div className="py-3.5 space-y-2.5">
                  <span className="block text-[13px] font-medium text-[#ECEEF2]">
                    放入光盘时自动操作
                  </span>

                  <div className="grid grid-cols-1 sm:grid-cols-3 gap-2">
                    {OPTICAL_AUTO_ACTION_OPTIONS.map((opt) => {
                      const active = opticalAutoAction === opt.value;
                      return (
                        <button
                          key={opt.value}
                          type="button"
                          onClick={() =>
                            void commitSettingsImmediate({
                              ...draft,
                              opticalAutoAction: opt.value,
                            })
                          }
                          className={`py-1.5 px-3 rounded-md text-[12px] font-medium border transition-colors ${
                            active
                              ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                              : 'bg-[#0C0D10] hover:bg-white/[0.06] border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2]'
                          }`}
                        >
                          {opt.label}
                        </button>
                      );
                    })}
                  </div>
                </div>

                {/* Optical Lossless Ripping Save Directory */}
                <div className="pt-3.5 space-y-2">
                  <div className="flex items-center justify-between gap-2 flex-wrap">
                    <span className="text-[13px] font-medium text-[#ECEEF2]">抓轨保存目录</span>
                    <span className="text-[12px] text-[#6E7482]">
                      {customOpticalRipDir ? '自定义目录' : '跟随默认下载目录'}
                    </span>
                  </div>

                  <div className="flex flex-col sm:flex-row sm:items-center gap-2">
                    <div
                      title={effectiveOpticalRipDir || undefined}
                      className={`flex-1 min-w-0 px-3 py-2 rounded-lg bg-[#0C0D10] border border-white/[0.08] text-[13px] font-mono truncate ${
                        effectiveOpticalRipDir ? 'text-[#ECEEF2]' : 'text-[#6E7482]'
                      }`}
                    >
                      {effectiveOpticalRipDir || '未配置默认目录'}
                    </div>

                    <div className="flex items-center gap-2 shrink-0">
                      <button
                        type="button"
                        onClick={() => void handlePickOpticalRipDir()}
                        className="px-3 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors"
                      >
                        <FolderOpen className="w-3.5 h-3.5 text-[#D4A853]" />
                        <span>选择目录</span>
                      </button>

                      <button
                        type="button"
                        disabled={!customOpticalRipDir}
                        onClick={() => void handleResetOpticalRipDir()}
                        className="px-3 py-2 rounded-lg bg-white/[0.04] hover:bg-white/[0.08] border border-white/[0.08] text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 disabled:pointer-events-none"
                      >
                        <RotateCcw className="w-3.5 h-3.5" />
                        <span>跟随默认目录</span>
                      </button>
                    </div>
                  </div>
                </div>
              </div>
            </section>
          </>
        )}

        {/* TAB 4: Backup & Maintenance */}
        {activeTab === 'maintenance' && (
          <>
            {/* Library Audio Inspection & Deduplication Quick Launch */}
            <section className="rounded-xl bg-[#121419] border border-white/[0.06] px-5 py-4">
              <div className="flex items-baseline gap-3 flex-wrap pb-3.5 border-b border-white/[0.06]">
                <h3 className="text-[15px] font-semibold text-[#ECEEF2]">曲库维护</h3>
                <span className="text-[12px] font-mono tabular-nums text-[#6E7482]">
                  {localAlbumsCount} 张专辑
                </span>
              </div>

              <div className="divide-y divide-white/[0.06]">
                <button
                  type="button"
                  onClick={handleLaunchBatchPurity}
                  className="group w-full py-3.5 text-left flex items-center justify-between gap-4 transition-colors"
                >
                  <div className="space-y-0.5 min-w-0">
                    <h4 className="text-[13px] font-medium text-[#ECEEF2] group-hover:text-[#D4A853] transition-colors">
                      批量音源检测
                    </h4>
                    <p className="text-[12px] text-[#9BA1AE]">
                      检测实际有效位深、频谱截断与动态范围
                    </p>
                  </div>

                  <span className="text-[12px] font-medium text-[#D4A853] inline-flex items-center gap-1 shrink-0">
                    <span>打开</span>
                    <ChevronRight className="w-4 h-4 transition-transform group-hover:translate-x-0.5" />
                  </span>
                </button>

                <button
                  type="button"
                  onClick={handleLaunchDuplicateEditions}
                  className="group w-full pt-3.5 text-left flex items-center justify-between gap-4 transition-colors"
                >
                  <div className="space-y-0.5 min-w-0">
                    <h4 className="text-[13px] font-medium text-[#ECEEF2] group-hover:text-[#D4A853] transition-colors">
                      曲库去重
                    </h4>
                    <p className="text-[12px] text-[#9BA1AE]">
                      对比同名专辑规格并清理重复版本
                    </p>
                  </div>

                  <span className="text-[12px] font-medium text-[#D4A853] inline-flex items-center gap-1 shrink-0">
                    <span>打开</span>
                    <ChevronRight className="w-4 h-4 transition-transform group-hover:translate-x-0.5" />
                  </span>
                </button>
              </div>
            </section>

            {/* Cross-Machine Config & Playlist Backup */}
            <section className="rounded-xl bg-[#121419] border border-white/[0.06] px-5 py-4 space-y-3.5">
              <div className="space-y-0.5">
                <h3 className="text-[15px] font-semibold text-[#ECEEF2]">配置与歌单备份</h3>
                <p className="text-[12px] text-[#9BA1AE]">
                  导出或恢复设置、自建歌单、收藏与解析规则
                </p>
              </div>

              <div className="flex flex-wrap items-center gap-3">
                <button
                  type="button"
                  onClick={() => void handleExportBackup()}
                  disabled={exportingBackup || importingBackup}
                  className="px-4 py-2 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[13px] inline-flex items-center gap-2 transition-colors disabled:opacity-50"
                >
                  {exportingBackup ? (
                    <Loader2 className="w-4 h-4 animate-spin" />
                  ) : (
                    <Download className="w-4 h-4" />
                  )}
                  <span>{exportingBackup ? '正在导出...' : '导出备份'}</span>
                </button>

                <button
                  type="button"
                  onClick={() => void handleImportBackup()}
                  disabled={exportingBackup || importingBackup}
                  className="px-4 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.08] font-medium text-[13px] inline-flex items-center gap-2 transition-colors disabled:opacity-50"
                >
                  {importingBackup ? (
                    <Loader2 className="w-4 h-4 animate-spin text-[#D4A853]" />
                  ) : (
                    <Upload className="w-4 h-4 text-[#D4A853]" />
                  )}
                  <span>{importingBackup ? '正在导入...' : '导入备份'}</span>
                </button>
              </div>

              <p className="text-[12px] text-[#6E7482]">
                备份不包含账号密码与网盘登录凭证
              </p>
            </section>

            {/* Collapsed Advanced Maintenance Accordion */}
            <section className="rounded-xl bg-[#121419] border border-white/[0.06] overflow-hidden">
              <button
                type="button"
                onClick={() => setAdvancedOpen((v) => !v)}
                className="w-full px-5 py-3.5 flex items-center justify-between text-left hover:bg-white/[0.025] transition-colors"
              >
                <span className="text-[13px] font-medium text-[#9BA1AE]">站点解析规则</span>
                {advancedOpen ? (
                  <ChevronUp className="w-4 h-4 text-[#6E7482]" />
                ) : (
                  <ChevronDown className="w-4 h-4 text-[#6E7482]" />
                )}
              </button>

              {advancedOpen && (
                <div className="px-5 pb-5 pt-3 border-t border-white/[0.06] space-y-4">
                  <div className="flex flex-wrap items-center justify-between gap-3">
                    <p className="text-[12px] text-[#9BA1AE]">支持热更新站点解析规则配置</p>
                    <div className="flex items-center gap-2 flex-wrap">
                      <button
                        type="button"
                        onClick={() => void handleExportRules()}
                        disabled={rulesBusy}
                        className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5"
                      >
                        <Code2 className="w-3.5 h-3.5 text-[#D4A853]" />
                        <span>查看或导出规则</span>
                      </button>

                      <label className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5 cursor-pointer">
                        <Upload className="w-3.5 h-3.5 text-[#D4A853]" />
                        <span>导入规则文件</span>
                        <input
                          type="file"
                          accept=".json,application/json"
                          onChange={handleUploadRulesFile}
                          className="hidden"
                        />
                      </label>

                      <button
                        type="button"
                        onClick={() => void handleResetRules()}
                        disabled={rulesBusy}
                        className="px-3 py-1.5 rounded-lg bg-white/[0.04] hover:bg-white/[0.08] border border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] text-[12px] inline-flex items-center gap-1.5"
                      >
                        <RotateCcw className="w-3.5 h-3.5" />
                        <span>恢复默认</span>
                      </button>
                    </div>
                  </div>

                  {rulesEditorOpen && (
                    <div className="space-y-3 pt-2 border-t border-white/[0.06]">
                      <textarea
                        value={rulesJson}
                        onChange={(e) => setRulesJson(e.target.value)}
                        rows={10}
                        spellCheck={false}
                        placeholder="粘贴或编辑解析规则 JSON..."
                        className="w-full p-3.5 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] font-mono text-[#ECEEF2] leading-relaxed"
                      />
                      <div className="flex items-center justify-between gap-3">
                        <span className="text-[12px] text-[#9BA1AE]">点击应用规则立即生效</span>
                        <div className="flex items-center gap-2">
                          <button
                            type="button"
                            onClick={handleDownloadRulesFile}
                            disabled={!rulesJson.trim()}
                            className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] disabled:opacity-40"
                          >
                            另存为文件
                          </button>
                          <button
                            type="button"
                            onClick={() => void handleImportRules()}
                            disabled={rulesBusy}
                            className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 disabled:opacity-50"
                          >
                            {rulesBusy ? (
                              <Loader2 className="w-3.5 h-3.5 animate-spin" />
                            ) : (
                              <CheckCircle2 className="w-3.5 h-3.5" />
                            )}
                            <span>应用规则</span>
                          </button>
                        </div>
                      </div>
                    </div>
                  )}
                </div>
              )}
            </section>
          </>
        )}
      </div>
    </div>
  );
};
