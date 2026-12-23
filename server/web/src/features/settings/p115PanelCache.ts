/** 115 转存面板缓存：避免每次进入都「读取中…」 */

import type {
  P115Config,
  P115MakerKind,
  P115MakerTargets,
  P115TargetFolder,
  P115Task,
  P115SaveSource,
} from '@/lib/api';

export type P115PanelTab = 'overview' | 'extract' | 'tasks';

export type P115PanelSnapshot = {
  at: number;
  configured: boolean;
  /** Cookie 是否有效（false 时面板只显示登录入口） */
  authOk: boolean;
  authError: string;
  hint: string;
  targets: Record<P115SaveSource, P115TargetFolder>;
  /** 片商分类目录（六区 id → 目录） */
  makerTargets: P115MakerTargets;
  /** 六区清单（分类 / 类型） */
  makerKinds: P115MakerKind[];
  tab: P115PanelTab;
  quota: number | null;
  quotaTotal: number | null;
  quotaError: string;
  spaceUsedText: string;
  spaceTotalText: string;
  spaceUsed: number | null;
  spaceTotal: number | null;
  tasks: P115Task[];
  tasksLoaded: boolean;
  tasksError: string;
};

const TTL_MS = 120_000;

let cache: P115PanelSnapshot | null = null;

export function getP115PanelCache(): P115PanelSnapshot | null {
  return cache;
}

export function isP115PanelCacheFresh(ttlMs = TTL_MS): boolean {
  return cache != null && Date.now() - cache.at < ttlMs;
}

export function setP115PanelCache(next: Omit<P115PanelSnapshot, 'at'>): void {
  cache = { ...next, at: Date.now() };
}

export function patchP115PanelCache(
  patch: Partial<Omit<P115PanelSnapshot, 'at'>>,
): void {
  if (!cache) return;
  cache = { ...cache, ...patch, at: Date.now() };
}

/** 退出登录 / 切换账号时清空，避免上一账号的 115 配额与任务串台。 */
export function clearP115PanelCache(): void {
  cache = null;
}

/** 从 getP115 结果写一版最小缓存（无配额时） */
export function cacheFromP115Config(
  data: P115Config,
  targets: Record<P115SaveSource, P115TargetFolder>,
  makerTargets: P115MakerTargets,
  makerKinds: P115MakerKind[],
  prev?: P115PanelSnapshot | null,
): void {
  setP115PanelCache({
    configured: Boolean(data.configured),
    authOk: prev?.authOk ?? false,
    authError: prev?.authError ?? '',
    hint: data.cookieHint || '',
    targets,
    makerTargets,
    makerKinds,
    tab: prev?.tab && data.configured ? prev.tab : 'overview',
    quota: data.quota ?? prev?.quota ?? null,
    quotaTotal: data.quotaTotal ?? prev?.quotaTotal ?? null,
    quotaError: data.quotaError || prev?.quotaError || '',
    spaceUsedText: String(data.spaceUsedText ?? prev?.spaceUsedText ?? ''),
    spaceTotalText: String(data.spaceTotalText ?? prev?.spaceTotalText ?? ''),
    spaceUsed: data.spaceUsed ?? prev?.spaceUsed ?? null,
    spaceTotal: data.spaceTotal ?? prev?.spaceTotal ?? null,
    tasks: prev?.tasks ?? [],
    tasksLoaded: prev?.tasksLoaded ?? false,
    tasksError: prev?.tasksError ?? '',
  });
}
