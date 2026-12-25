/** 115 转存面板缓存：避免每次进入都「读取中…」 */

import type {
  Pan115Account,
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
  /** 115 账号快照（头像 / 昵称 / VIP），点刷新按钮才重新拉取 */
  account: Pan115Account | null;
  tasks: P115Task[];
  tasksLoaded: boolean;
  tasksError: string;
};

const TTL_MS = 120_000;
const STORAGE_KEY = 'rexhub:p115-panel:v1';

let cache: P115PanelSnapshot | null = null;
let loaded = false;

/** 从本地快照恢复上次面板状态：冷启动/刷新页面时先展示旧快照，再后台更新。 */
function readStoredCache(): P115PanelSnapshot | null {
  if (typeof window === 'undefined') return null;
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as P115PanelSnapshot | null;
    if (!parsed || typeof parsed !== 'object' || typeof parsed.at !== 'number') {
      return null;
    }
    return {
      ...parsed,
      // 任务列表不落盘，进入任务页时重新拉取
      tasks: [],
      tasksLoaded: false,
      tasksError: '',
    };
  } catch {
    try {
      window.localStorage.removeItem(STORAGE_KEY);
    } catch {
      // 隐私模式/存储不可用时忽略
    }
    return null;
  }
}

function persistCache(): void {
  if (typeof window === 'undefined' || !cache) return;
  try {
    const stored: P115PanelSnapshot = {
      ...cache,
      tasks: [],
      tasksLoaded: false,
      tasksError: '',
    };
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(stored));
  } catch {
    // localStorage 满或被禁用时忽略，内存缓存仍可用
  }
}

export function getP115PanelCache(): P115PanelSnapshot | null {
  if (!loaded) {
    loaded = true;
    cache = readStoredCache();
  }
  return cache;
}

export function isP115PanelCacheFresh(ttlMs = TTL_MS): boolean {
  return cache != null && Date.now() - cache.at < ttlMs;
}

export function setP115PanelCache(next: Omit<P115PanelSnapshot, 'at'>): void {
  loaded = true;
  cache = { ...next, at: Date.now() };
  persistCache();
}

export function patchP115PanelCache(
  patch: Partial<Omit<P115PanelSnapshot, 'at'>>,
): void {
  if (!cache) return;
  cache = { ...cache, ...patch, at: Date.now() };
  // 任务轮询只更新内存，不反复写 localStorage
  const affectsStored = Object.keys(patch).some(
    (key) => key !== 'tasks' && key !== 'tasksLoaded' && key !== 'tasksError',
  );
  if (affectsStored) persistCache();
}

/** 退出登录 / 切换账号时清空，避免上一账号的 115 配额与任务串台。 */
export function clearP115PanelCache(): void {
  loaded = true;
  cache = null;
  if (typeof window !== 'undefined') {
    try {
      window.localStorage.removeItem(STORAGE_KEY);
    } catch {
      // 忽略存储不可用
    }
  }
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
    account: prev?.account ?? null,
    tasks: prev?.tasks ?? [],
    tasksLoaded: prev?.tasksLoaded ?? false,
    tasksError: prev?.tasksError ?? '',
  });
}
