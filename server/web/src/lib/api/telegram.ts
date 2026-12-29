/**
 * Telegram 群组下载管理接口（RexHub 纯 Rust 内置实现）。
 */
import { apiFetch } from './client';

async function request<T = Record<string, unknown>>(
  path: string,
  init?: RequestInit,
): Promise<T> {
  const res = await apiFetch(`/telegram${path}`, init);
  let data: unknown = null;
  try {
    data = await res.json();
  } catch {
    /* ignore */
  }
  if (!res.ok) {
    const obj = (data || {}) as Record<string, unknown>;
    const msg =
      (typeof obj.detail === 'string' && obj.detail) ||
      (typeof obj.message === 'string' && obj.message) ||
      `请求失败 ${res.status}`;
    throw new Error(msg);
  }
  return data as T;
}

function jsonInit(method: string, body: unknown): RequestInit {
  return { method, body: JSON.stringify(body) };
}

export type TelegramStatus = {
  ok?: boolean;
  authorized?: boolean;
  connected?: boolean;
  need_api?: boolean;
  connecting?: boolean;
  message?: string;
  api_configured?: boolean;
  proxy?: string | null;
  user?: {
    id?: number;
    username?: string | null;
    first_name?: string | null;
    last_name?: string | null;
    full_name?: string | null;
    phone?: string | null;
  } | null;
};

export type TelegramChat = {
  id: number;
  title: string;
  username?: string;
  kind?: string;
};

export type TelegramTask = {
  id: number;
  chat_id: string;
  chat_title: string;
  status: string;
  media_types?: string[];
  include_tags?: string[];
  caption_keywords?: string[];
  tag_match_mode?: string;
  download_order?: string;
  start_message_id?: number;
  end_message_id?: number | null;
  start_date?: string | null;
  end_date?: string | null;
  file_formats?: string[] | string;
  min_file_bytes?: number;
  max_file_bytes?: number;
  delay_min?: number;
  delay_max?: number;
  test_duration_sec?: number;
  concurrency?: number;
  downloaded_count?: number;
  processed_count?: number;
  failed_count?: number;
  skipped_count?: number;
  tag_match_count?: number;
  tag_processed_count?: number;
  index_media_count?: number;
  queue_count?: number;
  last_log?: string | null;
  last_error?: string | null;
  max_messages?: number | null;
  created_at?: string;
  updated_at?: string;
  test_mode?: boolean;
  download_mode?: string;
  live?: {
    phase?: string;
    chat_title?: string;
    index?: {
      scanned_count?: number;
      media_count?: number;
      last_message_id?: number;
      status?: string;
      last_error?: string | null;
    };
    current?: Array<{
      message_id?: number;
      file_name?: string;
      bytes?: number;
      size?: number;
      percent?: number;
      speed?: number;
    }>;
  } | null;
};

export type TelegramTaskFile = {
  id?: number;
  message_id?: number;
  file_name?: string;
  file_path?: string;
  media_type?: string | null;
  caption?: string;
  tags?: string[];
  msg_date?: string | null;
  size?: number;
  status?: string;
  error?: string | null;
  completed?: boolean;
  created_at?: string;
};

export type TelegramHistoryItem = {
  id: number;
  task_id: number;
  message_id: number;
  chat_id: string;
  chat_title: string;
  file_name: string;
  file_path: string;
  media_type: string;
  size: number;
  status: string;
  error?: string | null;
  created_at: string;
  media_kind?: 'image' | 'video' | 'audio' | 'file' | string;
  previewable?: boolean;
  file_missing?: boolean;
  caption?: string;
  tags?: string[];
  msg_date?: string | null;
};

export type TelegramIndexMeta = {
  chat_id: string;
  chat_title?: string;
  last_scan_at?: string | null;
  last_message_id?: number;
  media_count?: number;
  scanned_count?: number;
  status?: string;
  scanning?: boolean;
  last_error?: string | null;
  auto_incremental?: boolean;
  auto_interval_min?: number;
};

export type TelegramIndexCoverage = {
  indexed_last?: number;
  chat_latest?: number;
  behind?: number;
  media_count?: number;
  complete?: boolean;
  action?: string;
  reason?: string;
};

export async function tgStatus() {
  return request<TelegramStatus>('/status');
}

export async function tgSendCode(body: {
  phone: string;
  api_id?: number;
  api_hash?: string;
}) {
  return request('/send-code', jsonInit('POST', body));
}

export async function tgSignIn(code: string) {
  return request('/sign-in', jsonInit('POST', { code }));
}

export async function tgTwoFa(password: string) {
  return request('/2fa', jsonInit('POST', { password }));
}

export async function tgLogout() {
  return request('/logout', jsonInit('POST', {}));
}

export async function tgTestConnection() {
  return request('/test-connection', jsonInit('POST', {}));
}

export async function tgReconnect() {
  return request('/reconnect', jsonInit('POST', {}));
}

export async function tgChats(q = '') {
  const qs = q ? `?q=${encodeURIComponent(q)}` : '';
  return request<{ ok?: boolean; chats?: TelegramChat[]; message?: string }>(
    `/chats${qs}`,
  );
}

export async function tgTasks() {
  return request<{ ok?: boolean; tasks?: TelegramTask[] }>('/tasks');
}

export async function tgTaskDetail(id: number) {
  return request<TelegramTask>(`/tasks/${id}`);
}

export async function tgCreateTask(body: Record<string, unknown>) {
  return request('/tasks', jsonInit('POST', body));
}

export async function tgCreateTasksBatch(body: Record<string, unknown>) {
  return request('/tasks/batch', jsonInit('POST', body));
}

export async function tgUpdateTask(
  id: number,
  body: Record<string, unknown>,
) {
  return request(`/tasks/${id}/settings`, jsonInit('PATCH', body));
}

export async function tgStartTask(id: number) {
  return request(`/tasks/${id}/start`, jsonInit('POST', {}));
}

export async function tgPauseTask(id: number) {
  return request(`/tasks/${id}/pause`, jsonInit('POST', {}));
}

export async function tgDeleteTask(id: number) {
  const res = await apiFetch(`/telegram/tasks/${id}`, { method: 'DELETE' });
  if (!res.ok) throw new Error(`删除失败 ${res.status}`);
  return res.json();
}

export async function tgClearLog(id: number) {
  return request(`/tasks/${id}/clear-log`, jsonInit('POST', {}));
}

export async function tgTaskFiles(
  id: number,
  kind: 'matches' | 'done' | 'queue' = 'queue',
  limit = 50,
  offset = 0,
) {
  return request<{
    ok?: boolean;
    items?: TelegramTaskFile[];
    total?: number;
    active_count?: number;
    active?: Array<{
      message_id?: number;
      file_name?: string;
      bytes?: number;
      size?: number;
      speed?: number;
    }>;
    live?: { phase?: string; current?: unknown[] } | null;
  }>(`/tasks/${id}/files?kind=${kind}&limit=${limit}&offset=${offset}`);
}

export async function tgIndexAutoScan(
  chatId: string,
  body: { auto_incremental: boolean; auto_interval_min: number; chat_title?: string },
) {
  return request<{
    ok?: boolean;
    auto_incremental?: boolean;
    auto_interval_min?: number;
  }>(`/index/${chatId}/auto-scan`, jsonInit('PATCH', body));
}

export async function tgIndexOverview(chatId: string) {
  return request<{
    ok?: boolean;
    meta?: TelegramIndexMeta;
    coverage?: TelegramIndexCoverage;
  }>(`/index/${chatId}`);
}

export async function tgHistory(params: {
  q?: string;
  chat_id?: string;
  status?: string;
  media_type?: string;
  limit?: number;
  offset?: number;
}) {
  const qs = new URLSearchParams();
  if (params.q) qs.set('q', params.q);
  if (params.chat_id) qs.set('chat_id', params.chat_id);
  if (params.status) qs.set('status', params.status);
  if (params.media_type) qs.set('media_type', params.media_type);
  qs.set('limit', String(params.limit ?? 50));
  qs.set('offset', String(params.offset ?? 0));
  return request<{
    ok?: boolean;
    items?: TelegramHistoryItem[];
    total?: number;
  }>(`/history?${qs.toString()}`);
}

export function tgHistoryFileUrl(id: number) {
  return `/api/telegram/history/${id}/file`;
}

export async function tgHistoryGroups(params: { q?: string; status?: string }) {
  const qs = new URLSearchParams();
  if (params.q) qs.set('q', params.q);
  if (params.status) qs.set('status', params.status);
  return request<{
    ok?: boolean;
    groups?: Array<{ chat_id: string; chat_title: string; count: number }>;
  }>(`/history/groups?${qs.toString()}`);
}

export async function tgIndexMeta(chatId: string) {
  return request<TelegramIndexMeta & { ok?: boolean }>(
    `/index/${encodeURIComponent(chatId)}/meta`,
  );
}

export async function tgIndexScan(
  chatId: string,
  body: { full?: boolean; chat_title?: string },
) {
  return request(`/index/${encodeURIComponent(chatId)}/scan`, jsonInit('POST', body));
}

export async function tgIndexStop(chatId: string) {
  return request(`/index/${encodeURIComponent(chatId)}/stop`, jsonInit('POST', {}));
}

export async function tgIndexTags(chatId: string) {
  return request<{
    ok?: boolean;
    tags?: Array<{ tag: string; count: number }>;
    bundles?: Array<{ tags: string[]; count: number; manual?: boolean }>;
    manual_links?: string[][];
    blacklist?: string[];
    related?: Record<string, string[]>;
  }>(`/index/${encodeURIComponent(chatId)}/tags`);
}

export async function tgIndexTagLinks(chatId: string) {
  return request<{ ok?: boolean; links?: string[][] }>(
    `/index/${encodeURIComponent(chatId)}/tag-links`,
  );
}

export async function tgAddTagLink(chatId: string, tags: string[]) {
  return request<{ ok?: boolean; links?: string[][]; message?: string }>(
    `/index/${encodeURIComponent(chatId)}/tag-links`,
    jsonInit('POST', { tags }),
  );
}

export async function tgDeleteTagLink(chatId: string, tags: string[]) {
  return request<{ ok?: boolean; links?: string[][]; message?: string }>(
    `/index/${encodeURIComponent(chatId)}/tag-links`,
    { method: 'DELETE', body: JSON.stringify({ tags }) },
  );
}

export async function tgIndexItems(
  chatId: string,
  params: {
    tag?: string;
    tags?: string[];
    tagMatchMode?: string;
    q?: string;
    limit?: number;
    offset?: number;
  },
) {
  const qs = new URLSearchParams();
  if (params.tags && params.tags.length > 0) {
    qs.set('tags', params.tags.join(','));
  } else if (params.tag) {
    qs.set('tag', params.tag);
  }
  if (params.tagMatchMode) qs.set('tag_match_mode', params.tagMatchMode);
  if (params.q) qs.set('q', params.q);
  qs.set('limit', String(params.limit ?? 50));
  qs.set('offset', String(params.offset ?? 0));
  return request<{
    ok?: boolean;
    items?: Array<{
      message_id?: number;
      media_type?: string | null;
      caption?: string;
      tags?: string[];
      msg_date?: string | null;
      grouped_id?: string | null;
    }>;
    total?: number;
  }>(`/index/${encodeURIComponent(chatId)}/items?${qs.toString()}`);
}

export async function tgReorganizeLocal(id: number) {
  return request<{ ok?: boolean; message?: string; moves?: number }>(
    `/tasks/${id}/reorganize-local`,
    jsonInit('POST', {}),
  );
}

export async function tgDefaults() {
  return request<{
    ok?: boolean;
    settings?: {
      max_parallel_chats?: number;
      download_delay?: number;
      download_delay_min?: number;
      download_delay_max?: number;
      max_retries?: number;
      max_flood_wait?: number;
      failed_retry_interval_sec?: number;
      monitor_heartbeat_sec?: number;
      test_mode?: boolean;
      test_duration_sec?: number;
    };
  }>('/tasks/settings/defaults');
}

export async function tgCommonChats() {
  return request<{ ok?: boolean; chats?: TelegramChat[] }>(
    '/settings/common-chats',
  );
}

export async function tgSaveCommonChats(
  chats: Array<{ id: string | number; title: string; username?: string; kind?: string }>,
) {
  return request<{ ok?: boolean; chats?: TelegramChat[] }>(
    '/settings/common-chats',
    jsonInit('PUT', { chats }),
  );
}

export async function tgRuntime() {
  return request<Record<string, unknown>>('/settings/runtime');
}

export async function tgPutRuntime(body: Record<string, unknown>) {
  return request('/settings/runtime', jsonInit('PUT', body));
}

export async function tgBlacklist() {
  return request<{ ok?: boolean; tags?: string[] }>('/settings/tag-blacklist');
}

export async function tgAddBlacklist(tag: string) {
  return request('/settings/tag-blacklist', jsonInit('POST', { tag }));
}

export async function tgDeleteBlacklist(tag: string) {
  const res = await apiFetch(
    `/telegram/settings/tag-blacklist/${encodeURIComponent(tag)}`,
    { method: 'DELETE' },
  );
  if (!res.ok) throw new Error(`删除失败 ${res.status}`);
  return res.json();
}

export async function tgResetBlacklist() {
  return request('/settings/tag-blacklist/reset', jsonInit('POST', {}));
}
