/**
 * 登录注册与用户管理
 *
 * 由 lib/api.ts 拆分而来；对外统一从 `@/lib/api` 导入，请不要直接引用本文件。
 */
import { apiFetch, parseError } from './client';
import type { Envelope } from './client';
import type { AuthUser } from '@/types/resource';

export interface AuthStatus {
  /** 元库是否已有账号：false = 首次部署，走创建管理员流程 */
  has_users: boolean;
}

export async function authStatus(): Promise<AuthStatus> {
  const res = await apiFetch('/auth/status');
  if (!res.ok) throw new Error(await parseError(res));
  return ((await res.json()) as Envelope<AuthStatus>).data;
}

export async function authMe(): Promise<AuthUser | null> {
  const res = await apiFetch('/auth/me');
  if (res.status === 401) return null;
  if (!res.ok) throw new Error(await parseError(res));
  return ((await res.json()) as Envelope<AuthUser>).data;
}

export async function authLogin(username: string, password: string): Promise<AuthUser> {
  const res = await apiFetch('/auth/login', {
    method: 'POST',
    body: JSON.stringify({ username, password }),
  });
  if (!res.ok) throw new Error(await parseError(res));
  return ((await res.json()) as Envelope<AuthUser>).data;
}

/** 首次创建管理员账号（库里已有账号时后端会拒绝） */
export async function authRegister(
  username: string,
  password: string,
): Promise<AuthUser> {
  const res = await apiFetch('/auth/register', {
    method: 'POST',
    body: JSON.stringify({ username, password }),
  });
  if (!res.ok) throw new Error(await parseError(res));
  return ((await res.json()) as Envelope<AuthUser>).data;
}

export async function authLogout(): Promise<void> {
  const res = await apiFetch('/auth/logout', { method: 'POST' });
  if (!res.ok) throw new Error(await parseError(res));
}

export async function authChangePassword(
  currentPassword: string,
  newPassword: string,
): Promise<void> {
  const res = await apiFetch('/auth/password', {
    method: 'POST',
    body: JSON.stringify({
      current_password: currentPassword,
      new_password: newPassword,
    }),
  });
  if (!res.ok) throw new Error(await parseError(res));
}

export async function listUsers(): Promise<AuthUser[]> {
  const res = await apiFetch('/auth/users');
  if (!res.ok) throw new Error(await parseError(res));
  return ((await res.json()) as Envelope<AuthUser[]>).data;
}

export async function adminCreateUser(
  username: string,
  password: string,
  isAdmin: boolean,
): Promise<AuthUser> {
  const res = await apiFetch('/auth/users', {
    method: 'POST',
    body: JSON.stringify({
      username,
      password,
      is_admin: isAdmin,
    }),
  });
  if (!res.ok) throw new Error(await parseError(res));
  return ((await res.json()) as Envelope<AuthUser>).data;
}

export async function adminSetUserRole(
  userId: number,
  isAdmin: boolean,
): Promise<AuthUser> {
  const res = await apiFetch(`/auth/users/${userId}/role`, {
    method: 'PUT',
    body: JSON.stringify({ is_admin: isAdmin }),
  });
  if (!res.ok) throw new Error(await parseError(res));
  return ((await res.json()) as Envelope<AuthUser>).data;
}

/** 强制下线：返回被吊销的会话数 */
export async function adminRevokeUserSessions(userId: number): Promise<number> {
  const res = await apiFetch(`/auth/users/${userId}/sessions/revoke`, {
    method: 'POST',
  });
  if (!res.ok) throw new Error(await parseError(res));
  const data = ((await res.json()) as Envelope<{ revoked: number }>).data;
  return data?.revoked ?? 0;
}

export async function adminDeleteUser(userId: number): Promise<void> {
  const res = await apiFetch(`/auth/users/${userId}`, { method: 'DELETE' });
  if (!res.ok) throw new Error(await parseError(res));
}

export async function adminResetUserPassword(
  userId: number,
  newPassword: string,
): Promise<void> {
  const res = await apiFetch(`/auth/users/${userId}/password`, {
    method: 'POST',
    body: JSON.stringify({ new_password: newPassword }),
  });
  if (!res.ok) throw new Error(await parseError(res));
}

export interface ApiToken {
  id: number;
  name: string;
  /** 展示用前缀，如 rxh_ab12cd（完整 Key 只在生成时返回一次） */
  prefix: string;
  scope?: 'read' | 'full';
  expires_at?: string | null;
  created_at?: string;
  last_used_at?: string | null;
}

export interface ApiTokenCreated extends ApiToken {
  token: string;
}

export async function listApiTokens(): Promise<ApiToken[]> {
  const res = await apiFetch('/auth/api-tokens');
  if (!res.ok) throw new Error(await parseError(res));
  return ((await res.json()) as Envelope<ApiToken[]>).data;
}

export async function createApiToken(
  name: string,
  scope: 'read' | 'full' = 'read',
): Promise<ApiTokenCreated> {
  const res = await apiFetch('/auth/api-tokens', {
    method: 'POST',
    body: JSON.stringify({ name, scope }),
  });
  if (!res.ok) throw new Error(await parseError(res));
  return ((await res.json()) as Envelope<ApiTokenCreated>).data;
}

export async function revokeApiToken(tokenId: number): Promise<void> {
  const res = await apiFetch(`/auth/api-tokens/${tokenId}`, { method: 'DELETE' });
  if (!res.ok) throw new Error(await parseError(res));
}

