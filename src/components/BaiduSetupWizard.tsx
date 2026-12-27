import React, { useEffect, useRef, useState } from 'react';
import {
  AlertCircle,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  Cloud,
  ExternalLink,
  Eye,
  EyeOff,
  Globe,
  HardDrive,
  KeyRound,
  Link2,
  Loader2,
  RefreshCw,
  Settings2,
  Unlink,
  X,
} from 'lucide-react';
import {
  formatBytes,
  getVipBadgeLabel,
  openExternalUrl,
  parseIpcError,
  tauriApi,
} from '../api/tauri';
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

interface BaiduSetupWizardProps {
  mode?: 'embedded' | 'modal';
  onClose?: () => void;
}

export const BaiduSetupWizard: React.FC<BaiduSetupWizardProps> = ({
  mode = 'embedded',
  onClose,
}) => {
  const baiduAuth = useAppStore((s) => s.baiduAuth);
  const settings = useAppStore((s) => s.settings);
  const refreshBaiduStatus = useAppStore((s) => s.refreshBaiduStatus);
  const pushToast = useAppStore((s) => s.pushToast);

  const baiduReady =
    baiduAuth.configured && baiduAuth.oauthConnected && baiduAuth.webSessionReady;

  const [showReconfigure, setShowReconfigure] = useState(!baiduReady);
  const [guideOpen, setGuideOpen] = useState(!baiduAuth.configured);
  const [manualModeOpen, setManualModeOpen] = useState(false);

  const [appKey, setAppKey] = useState('');
  const [savedAppKey, setSavedAppKey] = useState('');
  const [hasSavedSecret, setHasSavedSecret] = useState(false);
  const [secretKey, setSecretKey] = useState('');
  const [showSecret, setShowSecret] = useState(false);
  const [appDirName, setAppDirName] = useState(settings.baiduAppDirName || 'HiResDesk');
  const [savedAppDirName, setSavedAppDirName] = useState(
    settings.baiduAppDirName || 'HiResDesk',
  );

  const [useOob, setUseOob] = useState(true);
  const [pendingRedirectUri, setPendingRedirectUri] = useState<string | null>(null);
  const [pendingAuthorizeUrl, setPendingAuthorizeUrl] = useState<string | null>(null);
  const [oauthCode, setOauthCode] = useState('');

  const [savingConfig, setSavingConfig] = useState(false);
  const [oneClickBusy, setOneClickBusy] = useState(false);
  const [startingOauth, setStartingOauth] = useState(false);
  const [completingCode, setCompletingCode] = useState(false);
  const [openingWebLogin, setOpeningWebLogin] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [disconnecting, setDisconnecting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const modalRef = useRef<HTMLDivElement | null>(null);
  const isModalBusy =
    savingConfig ||
    oneClickBusy ||
    startingOauth ||
    completingCode ||
    openingWebLogin ||
    disconnecting;

  useEffect(() => {
    if (mode !== 'modal') return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!isModalBusy && onClose) {
          onClose();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [mode, isModalBusy, onClose]);

  useEffect(() => {
    if (!baiduReady) {
      setShowReconfigure(true);
    }
  }, [baiduReady]);

  useEffect(() => {
    let mounted = true;
    tauriApi
      .baiduGetConfig()
      .then((cfg) => {
        if (!mounted) return;
        if (cfg.appKey) {
          setAppKey(cfg.appKey);
          setSavedAppKey(cfg.appKey);
        }
        if (cfg.appDirName) {
          setAppDirName(cfg.appDirName);
          setSavedAppDirName(cfg.appDirName);
        }
        setHasSavedSecret(cfg.hasSecretKey);
      })
      .catch(() => {
        // Ignore if not yet configured
      });
    return () => {
      mounted = false;
    };
  }, []);

  useEffect(() => {
    if (settings.baiduAppDirName) {
      setAppDirName((prev) => prev || settings.baiduAppDirName);
      setSavedAppDirName((prev) => prev || settings.baiduAppDirName);
    }
  }, [settings.baiduAppDirName]);

  const vipInfo = getVipBadgeLabel(baiduAuth.vipType);
  const quotaPct =
    baiduAuth.totalBytes > 0
      ? Math.min(100, Math.round((baiduAuth.usedBytes / baiduAuth.totalBytes) * 100))
      : 0;

  const ensureConfigSavedIfEdited = async (): Promise<boolean> => {
    const trimmedKey = appKey.trim();
    const trimmedSecret = secretKey.trim();
    const normalizedDir = appDirName.trim() || 'HiResDesk';

    if (!trimmedKey) {
      if (baiduAuth.configured) return true;
      setErrorMsg('请先填写百度网盘 AppKey');
      return false;
    }
    if (!baiduAuth.configured && !hasSavedSecret && !trimmedSecret) {
      setErrorMsg('首次绑定请输入 SecretKey');
      return false;
    }

    const configChanged =
      !baiduAuth.configured ||
      Boolean(trimmedSecret) ||
      trimmedKey !== savedAppKey ||
      normalizedDir !== savedAppDirName;

    if (configChanged) {
      const saved = await tauriApi.baiduSaveConfig({
        appKey: trimmedKey,
        secretKey: trimmedSecret || null,
        appDirName: normalizedDir,
      });
      setSavedAppKey(trimmedKey);
      setSavedAppDirName(normalizedDir);
      setHasSavedSecret(saved.hasSecretKey);
      setSecretKey('');
      await refreshBaiduStatus();
    }
    return true;
  };

  const handleSaveConfigOnly = async () => {
    const trimmedKey = appKey.trim();
    const trimmedSecret = secretKey.trim();
    const normalizedDir = appDirName.trim() || 'HiResDesk';

    if (!trimmedKey) {
      setErrorMsg('请输入百度网盘 AppKey');
      return;
    }
    if (!baiduAuth.configured && !hasSavedSecret && !trimmedSecret) {
      setErrorMsg('首次配置请输入 SecretKey');
      return;
    }
    setSavingConfig(true);
    setErrorMsg(null);
    try {
      const saved = await tauriApi.baiduSaveConfig({
        appKey: trimmedKey,
        secretKey: trimmedSecret || null,
        appDirName: normalizedDir,
      });
      setSavedAppKey(trimmedKey);
      setSavedAppDirName(normalizedDir);
      setHasSavedSecret(saved.hasSecretKey);
      setSecretKey('');
      await refreshBaiduStatus();
      pushToast({
        tone: 'success',
        title: '应用凭证已保存',
        description: '点击「登录并授权百度网盘」完成连接',
      });
    } catch (err) {
      setErrorMsg(parseIpcError(err).message);
    } finally {
      setSavingConfig(false);
    }
  };

  const handleOneClickConnect = async (e?: React.FormEvent) => {
    if (e) e.preventDefault();
    setErrorMsg(null);
    setOneClickBusy(true);
    try {
      const ok = await ensureConfigSavedIfEdited();
      if (!ok) {
        setOneClickBusy(false);
        return;
      }
      const status = await tauriApi.baiduOneClickConnect();
      await refreshBaiduStatus();
      if (status.oauthConnected && status.webSessionReady) {
        setShowReconfigure(false);
        pushToast({
          tone: 'success',
          title: '百度网盘授权完成',
          description: status.userName
            ? `已连接 ${status.userName}`
            : '网盘授权已就绪',
        });
        if (mode === 'modal' && onClose) {
          onClose();
        }
      }
    } catch (err) {
      setErrorMsg(parseIpcError(err).message);
    } finally {
      setOneClickBusy(false);
    }
  };

  const handleStartOauth = async () => {
    setStartingOauth(true);
    setErrorMsg(null);
    try {
      const ok = await ensureConfigSavedIfEdited();
      if (!ok) return;
      const result = await tauriApi.baiduStartOauth(useOob);
      setPendingAuthorizeUrl(result.authUrl);
      setPendingRedirectUri(result.redirectUri);
      if (result.authUrl) {
        await openExternalUrl(result.authUrl);
      }
      await refreshBaiduStatus();
    } catch (err) {
      setErrorMsg(parseIpcError(err).message);
    } finally {
      setStartingOauth(false);
    }
  };

  const handleCompleteOauthCode = async () => {
    if (!oauthCode.trim()) {
      setErrorMsg('请粘贴授权码');
      return;
    }
    setCompletingCode(true);
    setErrorMsg(null);
    try {
      await tauriApi.baiduCompleteOauthCode(
        oauthCode.trim(),
        pendingRedirectUri || (useOob ? 'oob' : null),
      );
      await refreshBaiduStatus();
      setOauthCode('');
      setPendingAuthorizeUrl(null);
      pushToast({
        tone: 'success',
        title: '百度 OAuth 授权已完成',
      });
    } catch (err) {
      setErrorMsg(parseIpcError(err).message);
    } finally {
      setCompletingCode(false);
    }
  };

  const handleOpenWebLogin = async () => {
    setOpeningWebLogin(true);
    setErrorMsg(null);
    try {
      const status = await tauriApi.baiduOpenWebLogin();
      await refreshBaiduStatus();
      if (status.webSessionReady) {
        pushToast({
          tone: 'success',
          title: '百度网盘转存会话已就绪',
        });
      }
    } catch (err) {
      setErrorMsg(parseIpcError(err).message);
    } finally {
      setOpeningWebLogin(false);
    }
  };

  const handleRefresh = async () => {
    setRefreshing(true);
    try {
      await refreshBaiduStatus();
    } finally {
      setRefreshing(false);
    }
  };

  const handleDisconnect = async () => {
    setDisconnecting(true);
    try {
      await tauriApi.baiduDisconnect();
      await refreshBaiduStatus();
      setShowReconfigure(true);
      pushToast({
        tone: 'info',
        title: '已断开百度网盘授权',
      });
    } catch (err) {
      setErrorMsg(parseIpcError(err).message);
    } finally {
      setDisconnecting(false);
    }
  };

  const content = (
    <div className="space-y-4">
      {/* Live Status Overview Card */}
      <div className="rounded-xl bg-[#161920] border border-white/[0.07] p-4 space-y-3.5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-3 min-w-0">
            <div
              className={`w-9 h-9 rounded-lg flex items-center justify-center shrink-0 border ${
                baiduReady
                  ? 'bg-emerald-500/12 border-emerald-500/25 text-emerald-400'
                  : 'bg-[#D4A853]/12 border-[#D4A853]/25 text-[#D4A853]'
              }`}
            >
              <Cloud className="w-4 h-4" />
            </div>
            <div className="min-w-0">
              <div className="flex items-center gap-2 flex-wrap min-w-0">
                <span
                  title={baiduAuth.userName || '百度网盘'}
                  className="text-[13px] font-semibold text-[#ECEEF2] truncate max-w-[260px]"
                >
                  {baiduAuth.userName || '百度网盘'}
                </span>
                {baiduAuth.oauthConnected && (
                  <span
                    className={`px-1.5 py-0.5 rounded text-[11px] font-mono tabular-nums font-medium shrink-0 ${
                      vipInfo.tone === 'gold'
                        ? 'bg-[#D4A853]/12 text-[#D4A853] border border-[#D4A853]/25'
                        : vipInfo.tone === 'amber'
                          ? 'bg-amber-500/12 text-amber-300 border border-amber-500/25'
                          : 'bg-white/[0.06] text-[#9BA1AE] border border-white/[0.08]'
                    }`}
                  >
                    {vipInfo.label}
                  </span>
                )}
              </div>

              {baiduReady ? (
                <p className="text-[12px] text-emerald-400 mt-0.5 inline-flex items-center gap-1.5">
                  <CheckCircle2 className="w-3.5 h-3.5" />
                  <span>转存与下载已就绪</span>
                </p>
              ) : (
                <p className="text-[12px] text-[#9BA1AE] mt-0.5">
                  填写应用凭证后登录授权
                </p>
              )}
            </div>
          </div>

          <div className="flex items-center gap-2 flex-wrap">
            {baiduReady && mode === 'embedded' && (
              <button
                type="button"
                onClick={() => setShowReconfigure((v) => !v)}
                className="px-2.5 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] inline-flex items-center gap-1.5 transition-colors"
              >
                <Settings2 className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>{showReconfigure ? '收起配置' : '重新配置 / 切换账号'}</span>
              </button>
            )}
            <button
              type="button"
              onClick={() => void handleRefresh()}
              disabled={refreshing}
              className="px-2.5 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] inline-flex items-center gap-1.5 transition-colors"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${refreshing ? 'animate-spin' : ''}`} />
              <span>刷新</span>
            </button>
            {(baiduAuth.oauthConnected || baiduAuth.configured) && showReconfigure && (
              <button
                type="button"
                onClick={() => void handleDisconnect()}
                disabled={disconnecting}
                className="px-2.5 py-1.5 rounded-lg bg-rose-500/10 hover:bg-rose-500/18 border border-rose-500/25 text-rose-300 text-[12px] inline-flex items-center gap-1.5 transition-colors"
              >
                <Unlink className="w-3.5 h-3.5" />
                <span>断开</span>
              </button>
            )}
          </div>
        </div>

        {/* Cloud Quota Bar */}
        {baiduAuth.oauthConnected && baiduAuth.totalBytes > 0 && (
          <div className="pt-2.5 border-t border-white/[0.07] space-y-1.5">
            <div className="flex items-center justify-between text-[11px]">
              <span className="inline-flex items-center gap-1.5 text-[#9BA1AE]">
                <HardDrive className="w-3.5 h-3.5 text-[#D4A853]" />
                网盘空间
              </span>
              <span className="font-mono tabular-nums text-[#ECEEF2]">
                {formatBytes(baiduAuth.usedBytes)} / {formatBytes(baiduAuth.totalBytes)} ({quotaPct}%)
              </span>
            </div>
            <div className="h-1.5 w-full rounded-full bg-white/[0.07] overflow-hidden">
              <div
                className={`h-full rounded-full transition-all duration-300 ${
                  quotaPct > 90
                    ? 'bg-rose-500'
                    : quotaPct > 75
                      ? 'bg-amber-400'
                      : 'bg-[#D4A853]'
                }`}
                style={{ width: `${Math.max(2, quotaPct)}%` }}
              />
            </div>
          </div>
        )}
      </div>

      {errorMsg && (
        <div className="flex flex-wrap items-center justify-between gap-2.5 px-3.5 py-2.5 rounded-lg bg-rose-500/10 border border-rose-500/30 text-rose-200 text-[12px]">
          <div className="flex items-start gap-2.5 min-w-0 flex-1">
            <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
            <span className="break-words">{errorMsg}</span>
          </div>
          <div className="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              disabled={isModalBusy}
              onClick={() => void handleOneClickConnect()}
              className="px-2.5 py-1 rounded-md bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1 transition-colors disabled:opacity-45"
            >
              <RefreshCw className="w-3 h-3 text-[#D4A853]" />
              <span>重试授权</span>
            </button>
            {!manualModeOpen && (
              <button
                type="button"
                onClick={() => {
                  setShowReconfigure(true);
                  setManualModeOpen(true);
                }}
                className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.1] border border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] text-[12px] transition-colors"
              >
                手动授权码
              </button>
            )}
          </div>
        </div>
      )}

      {/* Streamlined Configuration & One-Click Authorization */}
      {(showReconfigure || mode === 'modal') && (
        <div className="space-y-3.5">
          {/* Collapsible AppKey Guide */}
          <div className="rounded-xl bg-[#161920] border border-white/[0.07] overflow-hidden">
            <button
              type="button"
              onClick={() => setGuideOpen((v) => !v)}
              className="w-full px-4 py-2.5 flex items-center justify-between text-left hover:bg-white/[0.03] transition-colors"
            >
              <span className="text-[12px] font-medium text-[#ECEEF2]">
                获取百度网盘 AppKey 与 SecretKey
              </span>
              {guideOpen ? (
                <ChevronUp className="w-4 h-4 text-[#9BA1AE]" />
              ) : (
                <ChevronDown className="w-4 h-4 text-[#9BA1AE]" />
              )}
            </button>
            {guideOpen && (
              <div className="px-4 pb-3.5 pt-1.5 border-t border-white/[0.06] text-[12px] text-[#9BA1AE] leading-relaxed">
                <ol className="list-decimal pl-5 space-y-1">
                  <li>
                    打开{' '}
                    <button
                      type="button"
                      onClick={() => void openExternalUrl('https://pan.baidu.com/union')}
                      className="inline-flex items-center gap-1 text-[#D4A853] hover:underline font-mono"
                    >
                      pan.baidu.com/union
                      <ExternalLink className="w-3 h-3" />
                    </button>{' '}
                    登录百度账号，进入「控制台 → 创建应用（个人软件）」。
                  </li>
                  <li>
                    应用名称填{' '}
                    <code className="px-1 py-0.5 rounded bg-white/[0.06] text-[#ECEEF2]">
                      HiResDesk
                    </code>
                    ，复制生成的 <strong className="text-[#ECEEF2]">AppKey</strong> 与{' '}
                    <strong className="text-[#ECEEF2]">SecretKey</strong> 填入下方并完成授权。
                  </li>
                </ol>
              </div>
            )}
          </div>

          {/* Credentials & Authorization Card */}
          <form
            onSubmit={handleOneClickConnect}
            className="rounded-xl bg-[#161920] border border-white/[0.07] p-4 space-y-4"
          >
            <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
              <div className="space-y-1">
                <label className="block text-[12px] text-[#9BA1AE]">AppKey</label>
                <input
                  type="text"
                  value={appKey}
                  onChange={(e) => setAppKey(e.target.value)}
                  placeholder="粘贴 AppKey"
                  className="w-full px-3 py-2 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono text-[#ECEEF2] placeholder:text-[#636978]"
                />
              </div>

              <div className="space-y-1">
                <label className="block text-[12px] text-[#9BA1AE]">SecretKey</label>
                <div className="relative">
                  <input
                    type={showSecret ? 'text' : 'password'}
                    value={secretKey}
                    onChange={(e) => setSecretKey(e.target.value)}
                    placeholder={
                      baiduAuth.configured || hasSavedSecret
                        ? '已保存（留空不变）'
                        : '粘贴 SecretKey'
                    }
                    className="w-full pl-3 pr-9 py-2 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono text-[#ECEEF2] placeholder:text-[#636978]"
                  />
                  <button
                    type="button"
                    onClick={() => setShowSecret((v) => !v)}
                    className="absolute right-2.5 top-1/2 -translate-y-1/2 text-[#636978] hover:text-[#ECEEF2]"
                    aria-label={showSecret ? '隐藏 SecretKey' : '显示 SecretKey'}
                  >
                    {showSecret ? (
                      <EyeOff className="w-3.5 h-3.5" />
                    ) : (
                      <Eye className="w-3.5 h-3.5" />
                    )}
                  </button>
                </div>
              </div>

              <div className="space-y-1 min-w-0">
                <label className="flex items-center gap-1 text-[12px] text-[#9BA1AE] min-w-0">
                  <span className="shrink-0">应用目录名</span>
                  <span
                    title={`/apps/${appDirName || 'HiResDesk'}`}
                    className="font-mono text-[#636978] truncate"
                  >
                    /apps/{appDirName || 'HiResDesk'}
                  </span>
                </label>
                <input
                  type="text"
                  value={appDirName}
                  onChange={(e) => setAppDirName(e.target.value)}
                  placeholder="HiResDesk"
                  className="w-full px-3 py-2 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono text-[#ECEEF2]"
                />
              </div>
            </div>

            <div className="flex flex-wrap items-center justify-between gap-3 pt-1">
              <div className="flex flex-wrap items-center gap-2.5">
                <button
                  type="submit"
                  disabled={oneClickBusy || savingConfig}
                  className="px-5 py-2.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[13px] inline-flex items-center justify-center gap-2 transition-colors disabled:opacity-50"
                >
                  {oneClickBusy ? (
                    <Loader2 className="w-4 h-4 animate-spin" />
                  ) : (
                    <Link2 className="w-4 h-4" />
                  )}
                  <span>
                    {oneClickBusy
                      ? '请在弹出窗口登录并授权...'
                      : '登录并授权百度网盘'}
                  </span>
                </button>

                <button
                  type="button"
                  onClick={() => void handleSaveConfigOnly()}
                  disabled={savingConfig || oneClickBusy}
                  className="px-3 py-2 rounded-lg bg-white/[0.04] hover:bg-white/[0.08] border border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  {savingConfig ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                  ) : (
                    <KeyRound className="w-3.5 h-3.5 text-[#D4A853]" />
                  )}
                  <span>仅保存凭证</span>
                </button>
              </div>

              <span className="text-[11px] text-[#636978]">
                保存凭证并在登录窗口完成网盘授权
              </span>
            </div>

            {/* Collapsed Manual Fallback Disclosure */}
            <div className="pt-2.5 border-t border-white/[0.07]">
              <button
                type="button"
                onClick={() => setManualModeOpen((v) => !v)}
                className="text-[12px] text-[#636978] hover:text-[#ECEEF2] inline-flex items-center gap-1 transition-colors"
              >
                <span>手动授权码</span>
                {manualModeOpen ? (
                  <ChevronUp className="w-3.5 h-3.5" />
                ) : (
                  <ChevronDown className="w-3.5 h-3.5" />
                )}
              </button>

              {manualModeOpen && (
                <div className="mt-3 grid grid-cols-1 md:grid-cols-2 gap-3">
                  <div className="p-3 rounded-lg bg-[#0C0D10] border border-white/[0.07] space-y-2.5">
                    <div className="flex items-center justify-between text-[12px]">
                      <span className="font-medium text-[#ECEEF2]">外部浏览器授权</span>
                      <label className="inline-flex items-center gap-1.5 text-[11px] text-[#9BA1AE] cursor-pointer">
                        <input
                          type="checkbox"
                          checked={useOob}
                          onChange={(e) => setUseOob(e.target.checked)}
                          className="accent-[#D4A853]"
                        />
                        <span>手动授权码模式</span>
                      </label>
                    </div>
                    <button
                      type="button"
                      onClick={() => void handleStartOauth()}
                      disabled={startingOauth}
                      className="w-full py-2 px-3 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center justify-center gap-1.5"
                    >
                      {startingOauth ? (
                        <Loader2 className="w-3.5 h-3.5 animate-spin" />
                      ) : (
                        <Link2 className="w-3.5 h-3.5 text-[#D4A853]" />
                      )}
                      <span>
                        {useOob ? '打开授权页获取授权码' : '启动本地回调授权'}
                      </span>
                    </button>
                    {(useOob || pendingAuthorizeUrl) && (
                      <div className="flex gap-2">
                        <input
                          type="text"
                          value={oauthCode}
                          onChange={(e) => setOauthCode(e.target.value)}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter') {
                              e.preventDefault();
                              void handleCompleteOauthCode();
                            }
                          }}
                          placeholder="粘贴授权码"
                          className="flex-1 min-w-0 px-2.5 py-1.5 rounded-lg bg-[#161920] border border-white/[0.08] text-[12px] font-mono text-[#ECEEF2]"
                        />
                        <button
                          type="button"
                          onClick={() => void handleCompleteOauthCode()}
                          disabled={completingCode}
                          className="px-3 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-medium shrink-0 disabled:opacity-50"
                        >
                          {completingCode ? '...' : '确认'}
                        </button>
                      </div>
                    )}
                  </div>

                  <div className="p-3 rounded-lg bg-[#0C0D10] border border-white/[0.07] flex flex-col justify-between space-y-2.5">
                    <div>
                      <span className="block text-[12px] font-medium text-[#ECEEF2]">
                        补登转存会话
                      </span>
                      <p className="text-[11px] text-[#636978] mt-0.5 leading-relaxed">
                        转存会话过期或使用手动授权码后，可单独补登网盘网页会话。
                      </p>
                    </div>
                    <button
                      type="button"
                      onClick={() => void handleOpenWebLogin()}
                      disabled={openingWebLogin}
                      className="w-full py-2 px-3 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center justify-center gap-1.5"
                    >
                      {openingWebLogin ? (
                        <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                      ) : (
                        <Globe className="w-3.5 h-3.5 text-[#D4A853]" />
                      )}
                      <span>网页登录补登会话</span>
                    </button>
                  </div>
                </div>
              )}
            </div>
          </form>
        </div>
      )}
    </div>
  );

  if (mode === 'modal') {
    return (
      <div
        ref={modalRef}
        role="dialog"
        aria-modal="true"
        data-top-modal="true"
        aria-label="百度网盘授权"
        className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
        onClick={(e) => {
          if (e.target === e.currentTarget && !isModalBusy && onClose) onClose();
        }}
      >
        <div className="w-full max-w-[760px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.1] shadow-popover overflow-hidden">
          <div className="px-5 py-4 border-b border-white/[0.07] flex items-center justify-between gap-4 shrink-0">
            <div className="min-w-0">
              <h2 className="text-[15px] font-semibold text-[#ECEEF2] truncate">
                百度网盘授权
              </h2>
              <p className="text-[12px] text-[#9BA1AE] mt-0.5 truncate">
                连接百度网盘以支持转存、下载与云端播放
              </p>
            </div>
            {onClose && (
              <button
                type="button"
                disabled={isModalBusy}
                onClick={onClose}
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40 shrink-0"
                aria-label="关闭向导"
              >
                <X className="w-4 h-4" />
              </button>
            )}
          </div>
          <div className="flex-1 min-h-0 overflow-y-auto p-5">{content}</div>
        </div>
      </div>
    );
  }

  return content;
};
