'use client';

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from 'react';
import {
  authLogin,
  authLogout,
  authMe,
  authRegister,
  authStatus,
} from '@/lib/api';
import type { AuthUser } from '@/types/resource';

type Status = 'loading' | 'anonymous' | 'authenticated' | 'offline';

type AuthContextValue = {
  status: Status;
  user: AuthUser | null;
  /** 管理员：创建首个账号自动成为管理员，之后由管理员在用户管理里指定 */
  isAdmin: boolean;
  /** 元库还没有任何账号：只能走创建管理员流程，有账号后只能登录 */
  needsSetup: boolean;
  login: (u: string, p: string) => Promise<void>;
  register: (u: string, p: string) => Promise<void>;
  logout: () => Promise<void>;
  refresh: () => Promise<void>;
};

const AuthCtx = createContext<AuthContextValue | null>(null);

export function AuthProvider({ children }: { children: ReactNode }) {
  const [status, setStatus] = useState<Status>('loading');
  const [user, setUser] = useState<AuthUser | null>(null);
  const [needsSetup, setNeedsSetup] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const [s, me] = await Promise.all([authStatus(), authMe()]);
      setNeedsSetup(!s.has_users);
      setUser(me);
      setStatus(me ? 'authenticated' : 'anonymous');
    } catch {
      // 只有 401 才算未登录；网络抖动 / 服务端异常进入 offline，避免把已登录用户踢回登录页
      setStatus((prev) => (prev === 'authenticated' ? prev : 'offline'));
    }
  }, []);

  useEffect(() => {
    let alive = true;
    const apply = (s: { has_users: boolean }, me: AuthUser | null) => {
      if (!alive) return;
      setNeedsSetup(!s.has_users);
      setUser(me);
      setStatus(me ? 'authenticated' : 'anonymous');
    };
    // 挂载后异步拉一次账号状态 + 会话；setState 在回调里，避免同步渲染级联
    Promise.all([authStatus(), authMe()]).then(
      ([s, me]) => apply(s, me),
      () => {
        if (alive) setStatus((prev) => (prev === 'authenticated' ? prev : 'offline'));
      },
    );
    return () => {
      alive = false;
    };
  }, []);

  // 任意请求返回 401（会话过期 / 被踢）时立刻回到未登录态
  useEffect(() => {
    const onUnauthorized = () => {
      setUser(null);
      setStatus('anonymous');
    };
    window.addEventListener('rexhub:unauthorized', onUnauthorized);
    return () => {
      window.removeEventListener('rexhub:unauthorized', onUnauthorized);
    };
  }, []);

  const isAdmin = Boolean(user?.is_admin);

  const value = useMemo<AuthContextValue>(
    () => ({
      status,
      user,
      isAdmin,
      needsSetup,
      refresh,
      async login(u, p) {
        const me = await authLogin(u, p);
        setUser(me);
        setNeedsSetup(false);
        setStatus('authenticated');
      },
      async register(u, p) {
        // 仅首次部署可用：创建管理员账号，后端在已有账号时会拒绝
        const me = await authRegister(u, p);
        setUser(me);
        setNeedsSetup(false);
        setStatus('authenticated');
      },
      async logout() {
        await authLogout();
        setUser(null);
        setStatus('anonymous');
      },
    }),
    [status, user, isAdmin, needsSetup, refresh],
  );

  return <AuthCtx.Provider value={value}>{children}</AuthCtx.Provider>;
}

export function useAuth() {
  const ctx = useContext(AuthCtx);
  if (!ctx) throw new Error('useAuth must be used within AuthProvider');
  return ctx;
}
