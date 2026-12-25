/**
 * 短剧：站点 / 片单 / 详情 / 播放流。
 *
 * 数据由 RexHub 聚合插件产出，前端只连本服务（同源，带 cookie）。
 */
import { API_BASE, apiFetch, parseError } from './client';

export type DramaSite = {
  id: string;
  routeId?: string;
  name: string;
  enabled: boolean;
  capabilities: string[];
  /** 内容分区：serious（常规）/ private（私密） */
  tier?: string;
  ui?: {
    shortdrama?: {
      title?: string;
      subtitle?: string;
      accent?: string;
      icon?: string;
      logo?: string;
      badge?: string;
    };
  };
};

export type DramaCard = {
  site: string;
  siteName: string;
  id: string;
  title: string;
  cover: string;
  description: string;
  season: number;
  episodeCount: number;
};

export type DramaEpisode = {
  id: string;
  title: string;
  episode: number;
  duration: number;
  disabled: boolean;
};

export type DramaSeries = {
  site: string;
  siteName: string;
  id: string;
  title: string;
  cover: string;
  description: string;
  season: number;
  episodeCount: number;
  albumId: string;
  complete: boolean;
  episodes: DramaEpisode[];
  seasons: DramaCard[];
};

export type DramaPage = {
  site: string;
  siteName: string;
  items: DramaCard[];
  hasMore: boolean;
  nextPage: number | null;
};

export type DramaFilterItem = {
  id: string;
  title: string;
};

export type DramaFilterGroup = {
  key?: string;
  title: string;
  items: DramaFilterItem[];
  /** 可选分类作用域：声明后只在指定分类下显示 */
  types?: string[];
};

export type DramaRank = {
  id: string;
  title: string;
  filters?: DramaFilterGroup[];
};

export type DramaRankGroup = {
  id: string;
  title: string;
  ranks: DramaRank[];
};

export type DramaLists = {
  groups: DramaRankGroup[];
  classes: DramaFilterItem[];
  rankings: DramaFilterItem[];
  filters: DramaFilterGroup[];
};

export type DramaCatalogFilter = {
  key: string;
  slot: number;
  value: string;
};

async function getJson<T>(path: string, signal?: AbortSignal): Promise<T> {
  const res = await apiFetch(path, { signal });
  if (!res.ok) throw new Error(await parseError(res));
  return (await res.json()) as T;
}

export async function fetchDramaSites(signal?: AbortSignal): Promise<DramaSite[]> {
  const data = await getJson<{ items: DramaSite[] }>('/shortdrama/sites', signal);
  return data.items ?? [];
}

export async function fetchDramaSearch(
  site: string,
  q: string,
  page = 1,
  signal?: AbortSignal,
): Promise<DramaPage> {
  const params = new URLSearchParams({ q, page: String(page) });
  return getJson<DramaPage>(
    `/shortdrama/${encodeURIComponent(site)}/search?${params}`,
    signal,
  );
}

export async function fetchDramaLists(
  site: string,
  signal?: AbortSignal,
): Promise<DramaLists> {
  const data = await getJson<Partial<DramaLists>>(
    `/shortdrama/${encodeURIComponent(site)}/lists`,
    signal,
  );
  return {
    groups: data.groups ?? [],
    classes: data.classes ?? [],
    rankings: data.rankings ?? [],
    filters: data.filters ?? [],
  };
}

export async function fetchDramaRank(
  site: string,
  group: string,
  rank: string,
  page = 1,
  signal?: AbortSignal,
  filter = '',
  limit = 0,
): Promise<DramaPage> {
  const params = new URLSearchParams({ group, rank, page: String(page) });
  if (filter) params.set('filter', filter);
  if (limit > 0) params.set('limit', String(limit));
  return getJson<DramaPage>(
    `/shortdrama/${encodeURIComponent(site)}/rank?${params}`,
    signal,
  );
}

/** 分类筛选页：tid 为分类 / 榜单 id，筛选值按 f_<key>@<slot> 透传。 */
export async function fetchDramaCatalog(
  site: string,
  options: {
    page?: number;
    tid?: string;
    filters?: DramaCatalogFilter[];
  },
  signal?: AbortSignal,
): Promise<DramaPage> {
  const params = new URLSearchParams({ page: String(options.page ?? 1) });
  if (options.tid) params.set('tid', options.tid);
  for (const filter of options.filters ?? []) {
    if (!filter.value) continue;
    params.set(`f_${filter.key}@${filter.slot}`, filter.value);
  }
  return getJson<DramaPage>(
    `/shortdrama/${encodeURIComponent(site)}/catalog?${params}`,
    signal,
  );
}

export async function fetchDramaSeries(
  site: string,
  seriesId: string,
  signal?: AbortSignal,
): Promise<DramaSeries> {
  return getJson<DramaSeries>(
    `/shortdrama/${encodeURIComponent(site)}/series/${encodeURIComponent(seriesId)}`,
    signal,
  );
}

/** 播放地址：同源转发，video 标签直接当 src 用。 */
export function dramaStreamUrl(site: string, episodeId: string): string {
  return `${API_BASE}/shortdrama/${encodeURIComponent(site)}/episodes/${encodeURIComponent(episodeId)}/stream`;
}
