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
import { useQueryClient } from '@tanstack/react-query';
import {
  authLogin,
  authLogout,
  authMe,
  authRegister,
  authStatus,
} from '@/lib/api';
import { clearDramaCaches } from '@/features/drama/useDramaScreen';
import { clearP115PanelCache } from '@/features/settings/p115PanelCache';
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
  const queryClient = useQueryClient();
  const [status, setStatus] = useState<Status>('loading');
  const [user, setUser] = useState<AuthUser | null>(null);
  const [needsSetup, setNeedsSetup] = useState(false);

  // 登录态切换（登录 / 登出 / 401 / 切换账号）时清掉所有客户端缓存，
  // 避免上一账号的 React Query、短剧与 115 数据串到下一账号。
  const resetClientCaches = useCallback(() => {
    queryClient.clear();
    clearDramaCaches();
    clearP115PanelCache();
  }, [queryClient]);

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
      resetClientCaches();
      setUser(null);
      setStatus('anonymous');
    };
    window.addEventListener('rexhub:unauthorized', onUnauthorized);
    return () => {
      window.removeEventListener('rexhub:unauthorized', onUnauthorized);
    };
  }, [resetClientCaches]);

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
        resetClientCaches();
        setUser(me);
        setNeedsSetup(false);
        setStatus('authenticated');
      },
      async register(u, p) {
        // 仅首次部署可用：创建管理员账号，后端在已有账号时会拒绝
        const me = await authRegister(u, p);
        resetClientCaches();
        setUser(me);
        setNeedsSetup(false);
        setStatus('authenticated');
      },
      async logout() {
        try {
          await authLogout();
        } catch {
          // 服务端不可达时也要清掉本地状态，避免停在已登录界面
        } finally {
          resetClientCaches();
          setUser(null);
          setStatus('anonymous');
        }
      },
    }),
    [status, user, isAdmin, needsSetup, refresh, resetClientCaches],
  );

  return <AuthCtx.Provider value={value}>{children}</AuthCtx.Provider>;
}

export function useAuth() {
  const ctx = useContext(AuthCtx);
  if (!ctx) throw new Error('useAuth must be used within AuthProvider');
  return ctx;
}
