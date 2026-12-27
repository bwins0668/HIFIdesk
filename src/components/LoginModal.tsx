import React, { useEffect, useRef, useState } from 'react';
import {
  AlertCircle,
  Eye,
  EyeOff,
  Globe,
  Loader2,
  Lock,
  Phone,
  X,
} from 'lucide-react';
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

export const LoginModal: React.FC = () => {
  const loginModalOpen = useAppStore((s) => s.loginModalOpen);
  const setLoginModalOpen = useAppStore((s) => s.setLoginModalOpen);
  const refreshSiteAuth = useAppStore((s) => s.refreshSiteAuth);
  const fetchCatalog = useAppStore((s) => s.fetchCatalog);
  const pushToast = useAppStore((s) => s.pushToast);

  const [phone, setPhone] = useState('');
  const [password, setPassword] = useState('');
  const [remember, setRemember] = useState(true);
  const [showPassword, setShowPassword] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [webviewLoading, setWebviewLoading] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const modalRef = useRef<HTMLDivElement | null>(null);
  const isBusy = submitting || webviewLoading;

  useEffect(() => {
    if (!loginModalOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!isBusy) {
          setLoginModalOpen(false);
        }
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [loginModalOpen, isBusy, setLoginModalOpen]);

  if (!loginModalOpen) return null;

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!phone.trim() || !password) {
      setErrorMsg('请输入手机号和密码');
      return;
    }
    setSubmitting(true);
    setErrorMsg(null);
    try {
      const status = await tauriApi.siteLogin(phone.trim(), password, remember);
      if (status.loggedIn) {
        await refreshSiteAuth();
        setLoginModalOpen(false);
        setPassword('');
        pushToast({
          tone: 'success',
          title: '账号登录成功',
          description: status.phoneMasked ? `已登录 ${status.phoneMasked}` : '已同步会话状态',
        });
        void fetchCatalog({ forceRefresh: true });
      } else {
        setErrorMsg('登录未生效，请核对手机号或密码，或使用网页登录');
      }
    } catch (err) {
      setErrorMsg(parseIpcError(err).message);
    } finally {
      setSubmitting(false);
    }
  };

  const handleWebviewLogin = async () => {
    setWebviewLoading(true);
    setErrorMsg(null);
    try {
      const status = await tauriApi.siteOpenWebviewLogin();
      await refreshSiteAuth();
      if (status.loggedIn) {
        setLoginModalOpen(false);
        pushToast({
          tone: 'success',
          title: '网页登录成功',
          description: status.phoneMasked || '已同步登录状态',
        });
        void fetchCatalog({ forceRefresh: true });
      } else {
        setErrorMsg('未检测到登录成功状态，请在弹窗完成登录后关闭窗口重试');
      }
    } catch (err) {
      setErrorMsg(parseIpcError(err).message);
    } finally {
      setWebviewLoading(false);
    }
  };

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="登录官网账号"
      className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !isBusy) setLoginModalOpen(false);
      }}
    >
      <div className="relative w-full max-w-[420px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.1] shadow-popover overflow-hidden">
        {/* Crisp Header */}
        <div className="px-5 py-4 flex items-start justify-between gap-4 border-b border-white/[0.07] shrink-0">
          <div className="min-w-0">
            <h2 className="text-[15px] font-semibold text-[#ECEEF2] truncate">登录账号</h2>
            <p className="text-[12px] text-[#9BA1AE] mt-0.5 truncate">
              同步在线目录与资源链接
            </p>
          </div>
          <button
            type="button"
            disabled={isBusy}
            onClick={() => setLoginModalOpen(false)}
            className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40 shrink-0"
            aria-label="关闭登录弹窗"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Form Body */}
        <form onSubmit={handleSubmit} className="flex-1 min-h-0 overflow-y-auto p-5 space-y-4">
          {errorMsg && (
            <div className="px-3 py-2.5 rounded-lg bg-rose-500/10 border border-rose-500/30 text-rose-200 text-[12px] space-y-2">
              <div className="flex items-start gap-2.5">
                <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                <span className="leading-relaxed break-words min-w-0">{errorMsg}</span>
              </div>
              <div className="flex justify-end">
                <button
                  type="button"
                  disabled={isBusy}
                  onClick={() => void handleWebviewLogin()}
                  className="px-2.5 py-1 rounded-md bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  <Globe className="w-3 h-3 text-[#D4A853]" />
                  <span>网页登录</span>
                </button>
              </div>
            </div>
          )}

          <div className="space-y-1.5">
            <label className="block text-[12px] font-medium text-[#9BA1AE]">
              手机号 / 账号
            </label>
            <div className="relative">
              <Phone className="w-4 h-4 text-[#636978] absolute left-3 top-1/2 -translate-y-1/2" />
              <input
                type="text"
                value={phone}
                onChange={(e) => setPhone(e.target.value)}
                placeholder="输入注册手机号"
                autoFocus
                className="w-full pl-9 pr-3 py-2 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] tabular-nums text-[#ECEEF2] placeholder:text-[#636978]"
              />
            </div>
          </div>

          <div className="space-y-1.5">
            <label className="block text-[12px] font-medium text-[#9BA1AE]">登录密码</label>
            <div className="relative">
              <Lock className="w-4 h-4 text-[#636978] absolute left-3 top-1/2 -translate-y-1/2" />
              <input
                type={showPassword ? 'text' : 'password'}
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                placeholder="输入登录密码"
                className="w-full pl-9 pr-9 py-2 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2] placeholder:text-[#636978]"
              />
              <button
                type="button"
                onClick={() => setShowPassword((v) => !v)}
                className="absolute right-3 top-1/2 -translate-y-1/2 text-[#636978] hover:text-[#ECEEF2]"
                aria-label={showPassword ? '隐藏密码' : '显示密码'}
              >
                {showPassword ? <EyeOff className="w-4 h-4" /> : <Eye className="w-4 h-4" />}
              </button>
            </div>
          </div>

          <label className="flex items-center gap-2 text-[12px] text-[#9BA1AE] cursor-pointer select-none">
            <input
              type="checkbox"
              checked={remember}
              onChange={(e) => setRemember(e.target.checked)}
              className="rounded border-white/20 bg-[#0C0D10] accent-[#D4A853]"
            />
            <span>保持登录状态</span>
          </label>

          <button
            type="submit"
            disabled={submitting || webviewLoading}
            className="w-full py-2.5 px-4 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[13px] flex items-center justify-center gap-2 transition-colors disabled:opacity-50"
          >
            {submitting && <Loader2 className="w-4 h-4 animate-spin" />}
            <span>{submitting ? '正在验证登录...' : '登录'}</span>
          </button>

          <div className="relative py-1">
            <div className="absolute inset-0 flex items-center">
              <div className="w-full border-t border-white/[0.07]" />
            </div>
            <div className="relative flex justify-center">
              <span className="px-2.5 bg-[#121419] text-[11px] text-[#636978]">
                遇到验证码时
              </span>
            </div>
          </div>

          <button
            type="button"
            onClick={() => void handleWebviewLogin()}
            disabled={submitting || webviewLoading}
            className="w-full py-2 px-4 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] font-medium text-[13px] flex items-center justify-center gap-2 transition-colors disabled:opacity-50"
          >
            {webviewLoading ? (
              <Loader2 className="w-4 h-4 animate-spin text-[#D4A853]" />
            ) : (
              <Globe className="w-4 h-4 text-[#D4A853]" />
            )}
            <span>{webviewLoading ? '等待网页登录完成...' : '网页登录'}</span>
          </button>
        </form>
      </div>
    </div>
  );
};
