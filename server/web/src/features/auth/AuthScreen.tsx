'use client';

import {
  useEffect,
  useRef,
  useState,
  type FormEvent,
  type ReactNode,
} from 'react';
import Image from 'next/image';
import { Eye, EyeOff } from 'lucide-react';
import { AppCenterModal } from '@/components/ui/AppCenterModal';
import { BackButton } from '@/components/ui/BackButton';
import { useAuth } from '@/providers/AuthProvider';

type Phase = 'gate' | 'login' | 'register';
type NavDir = 'push' | 'pop';
type DocKind = 'terms' | 'privacy';

const PUSH_MS = 250;
const BRAND = 'RexHub';

const DOC_TITLES: Record<DocKind, string> = {
  terms: '用户协议',
  privacy: '隐私政策',
};

const DOC_TEXT: Record<DocKind, string[]> = {
  terms: [
    '本系统为私人自部署工具，首次部署由部署者创建管理员账号，其余账号由管理员创建。',
    '请勿转借账号，请勿用于任何违法用途。',
    '管理员可随时重置密码、强制下线或删除账号。',
  ],
  privacy: [
    '账号、会话与设置仅保存在部署者自己的服务器（SQLite 元库），不会上传到外部服务。',
    '本系统不接入第三方统计或广告。',
    '搜索、播放会请求你在设置页配置的第三方服务，其数据处理受对应服务条款约束。',
    '管理员删除账号时会一并删除该账号的会话与 API 令牌记录。',
  ],
};

/**
 * 色花登录：门闸 → Push 登录/注册（Cookie 会话认证）
 */
export function AuthScreen() {
  const { login, register, needsSetup, refresh } = useAuth();
  const [phase, setPhase] = useState<Phase>('gate');
  const [prevPhase, setPrevPhase] = useState<Phase | null>(null);
  const [navDir, setNavDir] = useState<NavDir | null>(null);
  const [account, setAccount] = useState('');
  const [password, setPassword] = useState('');
  const [confirmPassword, setConfirmPassword] = useState('');
  const [showPassword, setShowPassword] = useState(false);
  const [showConfirmPassword, setShowConfirmPassword] = useState(false);
  const [agreed, setAgreed] = useState(false);
  const [doc, setDoc] = useState<DocKind | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState('');
  const [gateActionsSettled, setGateActionsSettled] = useState(false);
  const animatingRef = useRef(false);
  const timerRef = useRef<number | null>(null);

  const isForm = phase === 'login' || phase === 'register';
  const showBack = isForm || prevPhase === 'login' || prevPhase === 'register';

  useEffect(() => {
    return () => {
      if (timerRef.current != null) window.clearTimeout(timerRef.current);
    };
  }, []);

  useEffect(() => {
    if (gateActionsSettled || phase !== 'gate') return;
    const id = window.setTimeout(() => setGateActionsSettled(true), 250);
    return () => window.clearTimeout(id);
  }, [phase, gateActionsSettled]);

  function requireAgree() {
    if (!agreed) {
      setError('请先阅读并同意用户协议与隐私政策');
      return false;
    }
    return true;
  }

  function navigate(next: Phase, direction: NavDir) {
    if (animatingRef.current || next === phase) return;
    if (phase === 'gate') setGateActionsSettled(true);
    animatingRef.current = true;
    setPrevPhase(phase);
    setNavDir(direction);
    setPhase(next);
    setError('');
    if (timerRef.current != null) window.clearTimeout(timerRef.current);
    timerRef.current = window.setTimeout(() => {
      setPrevPhase(null);
      setNavDir(null);
      animatingRef.current = false;
      timerRef.current = null;
    }, PUSH_MS);
  }

  function openForm(next: 'login' | 'register') {
    if (!requireAgree()) return;
    setShowPassword(false);
    setShowConfirmPassword(false);
    if (next === 'register') setConfirmPassword('');
    navigate(next, 'push');
  }

  function goBack() {
    if (phase === 'login' || phase === 'register' || prevPhase === 'login' || prevPhase === 'register') {
      if (animatingRef.current) {
        if (timerRef.current != null) window.clearTimeout(timerRef.current);
        timerRef.current = null;
        animatingRef.current = false;
        setPrevPhase(null);
        setNavDir(null);
      }
      if (phase !== 'gate') navigate('gate', 'pop');
    }
  }

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    if (submitting) return;
    if (!requireAgree()) return;
    if (phase === 'register') {
      const chars = Array.from(password).length;
      if (chars < 8 || chars > 128) {
        setError('密码须为 8–128 位');
        return;
      }
      if (new TextEncoder().encode(password).length > 72) {
        setError('密码过长：最多 72 字节（中文约 24 个字符）');
        return;
      }
      if (password !== confirmPassword) {
        setError('两次输入的密码不一致');
        return;
      }
    }
    setSubmitting(true);
    setError('');
    try {
      if (phase === 'register') await register(account.trim(), password);
      else await login(account.trim(), password);
    } catch (err) {
      const message = err instanceof Error ? err.message : '操作失败，请稍后重试';
      setError(message);
      if (phase === 'register' && message.includes('已初始化')) {
        // 期间已被别人初始化：刷新状态并切到登录表单
        await refresh();
        setConfirmPassword('');
        setShowConfirmPassword(false);
        navigate('login', 'push');
        setError('系统已初始化，请使用账号登录');
      }
    } finally {
      setSubmitting(false);
    }
  }

  function renderGate() {
    return (
      <div className="login-gate">
        <div className="login-gate-brand">
          <div className="login-app-icon" aria-hidden>
            <Image
              src="/brand/logo.png"
              alt=""
              width={144}
              height={144}
              className="login-app-icon-img"
              priority
            />
          </div>
          <h1 className="login-brand">{BRAND}</h1>
          <p className="login-tagline">资源检索，磁力收藏</p>
        </div>
        <div className="login-gate-spacer" aria-hidden />
        <div
          className={
            gateActionsSettled
              ? 'login-gate-actions login-gate-actions--settled'
              : 'login-gate-actions'
          }
        >
          {error ? <p className="login-error login-error-gate">{error}</p> : null}
          <button
            type="button"
            className="login-btn-primary"
            disabled={submitting}
            onClick={() => openForm(needsSetup ? 'register' : 'login')}
          >
            {needsSetup ? '创建管理员账号' : '账号登录'}
          </button>
          <label className="login-terms">
            <input
              type="checkbox"
              checked={agreed}
              onChange={(e) => setAgreed(e.target.checked)}
            />
            <span>
              已阅读并同意{' '}
              <button
                type="button"
                className="login-terms-link"
                onClick={() => setDoc('terms')}
              >
                用户协议
              </button>{' '}
              &{' '}
              <button
                type="button"
                className="login-terms-link"
                onClick={() => setDoc('privacy')}
              >
                隐私政策
              </button>
            </span>
          </label>
        </div>
      </div>
    );
  }

  function renderForm(formPhase: 'login' | 'register') {
    return (
      <>
        <div className="login-form-head">
          <h2 className="login-title">
            {formPhase === 'login' ? '账号登录' : '创建管理员账号'}
          </h2>
        </div>
        <div className="login-scroll">
          <form className="login-form" onSubmit={(e) => void handleSubmit(e)}>
            <label className="login-field">
              <span className="login-label">账号</span>
              <input
                type="text"
                name="account"
                autoComplete="username"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                placeholder="字母、数字或下划线"
                value={account}
                onChange={(e) => setAccount(e.target.value)}
                required
                minLength={3}
                maxLength={32}
              />
            </label>
            <label className="login-field">
              <span className="login-label">密码</span>
              <div className="login-password-row">
                <input
                  type={showPassword ? 'text' : 'password'}
                  name="password"
                  autoComplete={
                    formPhase === 'login' ? 'current-password' : 'new-password'
                  }
                  placeholder={formPhase === 'login' ? '请输入密码' : '至少 8 位'}
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  required
                  minLength={8}
                  maxLength={128}
                />
                <button
                  type="button"
                  className="login-eye"
                  onClick={() => setShowPassword((v) => !v)}
                  aria-label={showPassword ? '隐藏密码' : '显示密码'}
                >
                  {showPassword ? (
                    <EyeOff size={18} strokeWidth={1.75} />
                  ) : (
                    <Eye size={18} strokeWidth={1.75} />
                  )}
                </button>
              </div>
            </label>
            {formPhase === 'register' ? (
              <label className="login-field">
                <span className="login-label">确认密码</span>
                <div className="login-password-row">
                  <input
                    type={showConfirmPassword ? 'text' : 'password'}
                    name="confirmPassword"
                    autoComplete="new-password"
                    placeholder="再次输入"
                    value={confirmPassword}
                    onChange={(e) => setConfirmPassword(e.target.value)}
                    required
                    minLength={8}
                    maxLength={128}
                  />
                  <button
                    type="button"
                    className="login-eye"
                    onClick={() => setShowConfirmPassword((v) => !v)}
                    aria-label={
                      showConfirmPassword ? '隐藏确认密码' : '显示确认密码'
                    }
                  >
                    {showConfirmPassword ? (
                      <EyeOff size={18} strokeWidth={1.75} />
                    ) : (
                      <Eye size={18} strokeWidth={1.75} />
                    )}
                  </button>
                </div>
              </label>
            ) : null}
            {error ? <p className="login-error">{error}</p> : null}
            <button
              type="submit"
              className="login-btn-primary login-form-submit"
              disabled={submitting}
            >
              {submitting
                ? '请稍候…'
                : formPhase === 'login'
                  ? '登录'
                  : '创建并登录'}
            </button>
          </form>
        </div>
      </>
    );
  }

  function renderPhase(p: Phase): ReactNode {
    if (p === 'gate') return renderGate();
    return renderForm(p);
  }

  function layerClass(role: 'current' | 'prev'): string {
    const parts = ['login-layer'];
    if (!navDir) return parts.join(' ');
    if (role === 'current') parts.push(`login-layer--enter-${navDir}`);
    else parts.push(`login-layer--exit-${navDir}`);
    return parts.join(' ');
  }

  const currentKey = isForm ? 'form' : 'gate';
  const prevKey =
    prevPhase == null ? null : prevPhase === 'gate' ? 'gate' : 'form';

  return (
    <div className="login-screen">
      <header className="login-top">
        {showBack ? (
          <BackButton
            iconOnly
            className="login-back"
            onClick={goBack}
            aria-label="返回"
          />
        ) : null}
      </header>
      <div className="login-stack">
        {prevPhase != null && prevKey != null ? (
          <div className={layerClass('prev')} key={`prev-${prevKey}`} aria-hidden>
            {renderPhase(prevPhase)}
          </div>
        ) : null}
        <div className={layerClass('current')} key={`cur-${currentKey}`}>
          {renderPhase(phase)}
        </div>
      </div>
      <AppCenterModal
        open={doc !== null}
        title={doc ? DOC_TITLES[doc] : ''}
        onClose={() => setDoc(null)}
        footer={
          <button
            type="button"
            className="app-btn-primary app-btn-block"
            onClick={() => setDoc(null)}
          >
            我知道了
          </button>
        }
      >
        {doc ? (
          <ul className="login-doc-list">
            {DOC_TEXT[doc].map((line) => (
              <li key={line}>{line}</li>
            ))}
          </ul>
        ) : null}
      </AppCenterModal>
    </div>
  );
}
