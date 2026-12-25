'use client';

import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
} from 'react';
import {
  fetchDramaCatalog,
  fetchDramaLists,
  fetchDramaRank,
  fetchDramaSearch,
  fetchDramaSeries,
  fetchDramaSites,
  type DramaCard,
  type DramaCatalogFilter,
  type DramaEpisode,
  type DramaFilterGroup,
  type DramaFilterItem,
  type DramaLists,
  type DramaSeries,
  type DramaSite,
} from '@/lib/api';
import { useTabPaneVisible } from '@/shell/TabPane';

export type RankSection = {
  id: string;
  group: string;
  title: string;
  items: DramaCard[];
  loading: boolean;
  error: string;
};

export type CatalogMode = 'shelf' | 'filter';

export const SHELF_LIMIT = 15;
const SHELF_MIN_ROWS = 3;
const EMPTY_LISTS: DramaLists = {
  groups: [],
  classes: [],
  rankings: [],
  filters: [],
};

type PagedCache = {
  items: DramaCard[];
  page: number;
  nextPage: number | null;
  hasMore: boolean;
  at: number;
};

function nextPageOf(hasMore: boolean, nextPage: number | null | undefined, page: number): number | null {
  if (!hasMore) return null;
  return nextPage && nextPage > 0 ? nextPage : page + 1;
}

type TimedValue<T> = { value: T; at: number };

const PAGE_CACHE_TTL = 5 * 60 * 1000;
const LISTS_CACHE_TTL = 10 * 60 * 1000;
const DETAIL_CACHE_TTL = 10 * 60 * 1000;
// 模块级缓存按会话累积，给每张表加条目上限，避免长期使用无限膨胀
const CACHE_MAX_ENTRIES = 120;

const sitesCache = new Map<string, TimedValue<DramaSite[]>>();
const listsCache = new Map<string, TimedValue<DramaLists>>();
const shelfCache = new Map<string, TimedValue<DramaCard[]>>();
const detailCache = new Map<string, TimedValue<DramaSeries>>();
const lastEpisodeCache = new Map<string, string>();
const rankPageCache = new Map<string, PagedCache>();
const searchPageCache = new Map<string, PagedCache>();
const catalogPageCache = new Map<string, PagedCache>();

type CatalogUiState = {
  mode: CatalogMode;
  activeTid: string;
  activeRankTitle: string;
  filterValues: Record<string, string>;
};
const catalogUiCache = new Map<string, CatalogUiState>();

/** 超过上限时按插入顺序淘汰最早的条目（Map 保持插入顺序）。 */
function capMap<K, V>(map: Map<K, V>, max = CACHE_MAX_ENTRIES) {
  while (map.size > max) {
    const oldest = map.keys().next();
    if (oldest.done) break;
    map.delete(oldest.value);
  }
}

function invalidateDramaSiteCaches() {
  sitesCache.clear();
  listsCache.clear();
  shelfCache.clear();
  rankPageCache.clear();
  searchPageCache.clear();
  catalogPageCache.clear();
  catalogUiCache.clear();
  detailCache.clear();
  lastEpisodeCache.clear();
}

/** 退出登录 / 切换账号时清空短剧缓存，避免上一账号的数据串到下一账号。 */
export function clearDramaCaches() {
  invalidateDramaSiteCaches();
}

function readTimed<T>(
  map: Map<string, TimedValue<T>>,
  key: string,
  ttl: number,
): T | null {
  const hit = map.get(key);
  if (!hit) return null;
  if (Date.now() - hit.at > ttl) {
    map.delete(key);
    return null;
  }
  return hit.value;
}

function writeTimed<T>(
  map: Map<string, TimedValue<T>>,
  key: string,
  value: T,
) {
  map.set(key, { value, at: Date.now() });
  capMap(map);
}

function defaultCatalogMode(lists: DramaLists): CatalogMode {
  return lists.rankings.length > 0 || lists.classes.length === 0
    ? 'shelf'
    : 'filter';
}

function computeShelfRows(lists: DramaLists): DramaFilterItem[] {
  const base =
    lists.rankings.length > 0
      ? lists.rankings
      : (lists.groups[0]?.ranks ?? []).map((rank) => ({
          id: rank.id,
          title: rank.title,
        }));
  const rows = base.slice();
  if (rows.length < SHELF_MIN_ROWS) {
    for (const cls of lists.classes) {
      if (rows.length >= SHELF_MIN_ROWS) break;
      if (!rows.some((row) => row.id === cls.id)) rows.push(cls);
    }
  }
  return rows;
}

function computeFilterParams(
  lists: DramaLists,
  activeTid: string,
  filterValues: Record<string, string>,
): DramaCatalogFilter[] {
  return lists.filters
    .map((group, index) => ({ group, index }))
    .filter(
      ({ group }) =>
        !group.types ||
        group.types.length === 0 ||
        group.types.includes(activeTid),
    )
    .map(({ group, index }) => ({
      key: group.key || '',
      slot: index,
      value: filterValues[String(index)] || '',
    }))
    .filter((item) => item.key && item.value);
}

function filterKeyOf(params: DramaCatalogFilter[]): string {
  return params
    .map((item) => `${item.key}@${item.slot}=${item.value}`)
    .join('&');
}

function buildCachedSections(
  site: string,
  group: string,
  rows: DramaFilterItem[],
): RankSection[] {
  return rows.map((row) => {
    const hit = readTimed(shelfCache, `${site}|${group}|${row.id}`, PAGE_CACHE_TTL);
    return {
      id: row.id,
      group,
      title: row.title,
      items: hit ?? [],
      loading: !hit,
      error: '',
    };
  });
}

export function useDramaSites() {
  // 所有 Tab 都会挂载：远离的短剧页不发请求，避免冷启动时串行拉起插件
  const visible = useTabPaneVisible();
  const [sites, setSites] = useState<DramaSite[]>(
    () => readTimed(sitesCache, 'sites', PAGE_CACHE_TTL) ?? [],
  );
  const [loading, setLoading] = useState(
    () => !readTimed(sitesCache, 'sites', PAGE_CACHE_TTL),
  );
  const [error, setError] = useState('');
  // 配置保存事件在设置页触发时短剧页不可见，也要记下刷新信号，回到短剧页时重新拉取
  const [refreshTick, setRefreshTick] = useState(0);

  useEffect(() => {
    const refresh = () => {
      invalidateDramaSiteCaches();
      setRefreshTick((n) => n + 1);
    };
    window.addEventListener('rexhub:shortdrama-sites', refresh);
    return () => window.removeEventListener('rexhub:shortdrama-sites', refresh);
  }, []);

  useEffect(() => {
    if (!visible) return;
    const ctrl = new AbortController();
    const load = async () => {
      const cached = readTimed(sitesCache, 'sites', PAGE_CACHE_TTL);
      if (cached) {
        setSites(cached);
        setLoading(false);
        setError('');
        return;
      }
      setLoading(true);
      setError('');
      try {
        const items = await fetchDramaSites(ctrl.signal);
        if (ctrl.signal.aborted) return;
        const enabled = items.filter((item) => item.enabled);
        writeTimed(sitesCache, 'sites', enabled);
        setSites(enabled);
      } catch (e: unknown) {
        if (ctrl.signal.aborted) return;
        setError(e instanceof Error ? e.message : '短剧站点加载失败');
      } finally {
        if (!ctrl.signal.aborted) setLoading(false);
      }
    };
    void load();
    return () => ctrl.abort();
  }, [visible, refreshTick]);

  return { sites, loading, error };
}

export function useDramaCatalog(site: string, onSearch: (q: string) => void) {
  const cachedLists = readTimed(listsCache, site, LISTS_CACHE_TTL);
  const savedUi = cachedLists ? catalogUiCache.get(site) : undefined;
  const bootMode =
    savedUi?.mode ?? (cachedLists ? defaultCatalogMode(cachedLists) : 'shelf');
  const bootTid =
    savedUi?.activeTid ??
    cachedLists?.classes[0]?.id ??
    cachedLists?.rankings[0]?.id ??
    '';
  const bootFilterValues = savedUi?.filterValues ?? {};
  const bootRankRows = cachedLists ? computeShelfRows(cachedLists) : [];
  const bootShelfGroup = cachedLists?.groups[0]?.id ?? 'shelf';
  const bootSections =
    cachedLists && bootMode === 'shelf'
      ? buildCachedSections(site, bootShelfGroup, bootRankRows)
      : [];
  const bootFilterKey =
    cachedLists && bootMode === 'filter'
      ? filterKeyOf(computeFilterParams(cachedLists, bootTid, bootFilterValues))
      : '';
  const bootCatalog =
    cachedLists && bootMode === 'filter'
      ? readPageCache(catalogPageCache, `${site}|${bootTid}|${bootFilterKey}`)
      : null;

  const [keyword, setKeyword] = useState('');
  const [lists, setLists] = useState<DramaLists>(cachedLists ?? EMPTY_LISTS);
  const [listsLoading, setListsLoading] = useState(!cachedLists);
  const [listsError, setListsError] = useState('');
  const [mode, setMode] = useState<CatalogMode>(bootMode);
  const [activeTid, setActiveTid] = useState(bootTid);
  const [activeRankTitle, setActiveRankTitle] = useState(
    savedUi?.activeRankTitle ?? '',
  );
  const [filterValues, setFilterValues] =
    useState<Record<string, string>>(bootFilterValues);
  const [sections, setSections] = useState<RankSection[]>(bootSections);
  const [items, setItems] = useState<DramaCard[]>(bootCatalog?.items ?? []);
  const [page, setPage] = useState(bootCatalog?.page ?? 1);
  const [nextPage, setNextPage] = useState<number | null>(
    bootCatalog ? nextPageOf(bootCatalog.hasMore, bootCatalog.nextPage, bootCatalog.page) : null,
  );
  const [hasMore, setHasMore] = useState(bootCatalog?.hasMore ?? false);
  const [gridLoading, setGridLoading] = useState(
    bootMode === 'filter' && !bootCatalog,
  );
  const [gridLoadingMore, setGridLoadingMore] = useState(false);
  const [gridError, setGridError] = useState('');
  const queryRef = useRef('');
  const prevSiteRef = useRef(site);

  const rankRows = useMemo<DramaFilterItem[]>(
    () => computeShelfRows(lists),
    [lists],
  );
  const shelfGroup = lists.groups[0]?.id ?? 'shelf';
  const canFilter = lists.classes.length > 0 || lists.filters.length > 0;

  const visibleFilters = useMemo(
    () =>
      lists.filters
        .map((group, index) => ({ group, index }))
        .filter(
          ({ group }) =>
            !group.types ||
            group.types.length === 0 ||
            group.types.includes(activeTid),
        ),
    [lists.filters, activeTid],
  );

  const filterParams = useMemo<DramaCatalogFilter[]>(
    () => computeFilterParams(lists, activeTid, filterValues),
    [lists, activeTid, filterValues],
  );

  const filterKey = filterKeyOf(filterParams);
  queryRef.current = `${site}|${activeTid}|${filterKey}`;

  useEffect(() => {
    const siteChanged = prevSiteRef.current !== site;
    prevSiteRef.current = site;
    if (siteChanged) {
      setKeyword('');
      setSections([]);
      setItems([]);
      setPage(1);
      setNextPage(null);
      setHasMore(false);
      setGridError('');
      setGridLoading(false);
      setGridLoadingMore(false);
    }
    const ctrl = new AbortController();
    const applyUi = (data: DramaLists) => {
      const saved = catalogUiCache.get(site);
      setActiveTid(
        saved?.activeTid ?? data.classes[0]?.id ?? data.rankings[0]?.id ?? '',
      );
      setActiveRankTitle(saved?.activeRankTitle ?? '');
      setFilterValues(saved?.filterValues ?? {});
      setMode(saved?.mode ?? defaultCatalogMode(data));
    };
    const cached = readTimed(listsCache, site, LISTS_CACHE_TTL);
    if (cached) {
      setLists(cached);
      setListsError('');
      setListsLoading(false);
      applyUi(cached);
      return () => ctrl.abort();
    }
    setListsLoading(true);
    setListsError('');
    setLists(EMPTY_LISTS);
    setMode('shelf');
    setActiveTid('');
    setActiveRankTitle('');
    setFilterValues({});

    const load = async () => {
      try {
        const data = await fetchDramaLists(site, ctrl.signal);
        if (ctrl.signal.aborted) return;
        writeTimed(listsCache, site, data);
        setLists(data);
        applyUi(data);
      } catch (e: unknown) {
        if (ctrl.signal.aborted) return;
        setListsError(e instanceof Error ? e.message : '榜单加载失败');
      } finally {
        if (!ctrl.signal.aborted) setListsLoading(false);
      }
    };
    void load();
    return () => ctrl.abort();
  }, [site]);

  // 记住当前浏览状态（榜单 / 筛选 / 分类 / 条件），从详情返回时原样恢复
  useEffect(() => {
    if (listsLoading || listsError) return;
    catalogUiCache.set(site, {
      mode,
      activeTid,
      activeRankTitle,
      filterValues,
    });
    capMap(catalogUiCache);
  }, [
    site,
    mode,
    activeTid,
    activeRankTitle,
    filterValues,
    listsLoading,
    listsError,
  ]);

  useEffect(() => {
    if (mode !== 'shelf' || listsLoading || listsError) return;
    const ctrl = new AbortController();
    const rows = rankRows;
    if (rows.length === 0) {
      setSections([]);
      return;
    }
    setSections(buildCachedSections(site, shelfGroup, rows));
    const missing = rows.filter(
      (row) =>
        !readTimed(
          shelfCache,
          `${site}|${shelfGroup}|${row.id}`,
          PAGE_CACHE_TTL,
        ),
    );
    if (missing.length === 0) return () => ctrl.abort();
    void Promise.all(
      missing.map(async (row) => {
        try {
          const data = await fetchDramaRank(
            site,
            shelfGroup,
            row.id,
            1,
            ctrl.signal,
            '',
            SHELF_LIMIT,
          );
          if (ctrl.signal.aborted) return;
          writeTimed(shelfCache, `${site}|${shelfGroup}|${row.id}`, data.items);
          setSections((prev) =>
            prev.map((item) =>
              item.id === row.id
                ? { ...item, items: data.items, loading: false }
                : item,
            ),
          );
        } catch (e: unknown) {
          if (ctrl.signal.aborted) return;
          const message = e instanceof Error ? e.message : '榜单加载失败';
          setSections((prev) =>
            prev.map((item) =>
              item.id === row.id
                ? { ...item, loading: false, error: message }
                : item,
            ),
          );
        }
      }),
    );
    return () => ctrl.abort();
  }, [site, mode, rankRows, listsLoading, listsError, shelfGroup]);

  useEffect(() => {
    if (mode !== 'filter' || listsLoading || listsError) return;
    const key = `${site}|${activeTid}|${filterKey}`;
    const cached = readPageCache(catalogPageCache, key);
    if (cached) {
      setItems(cached.items);
      setPage(cached.page);
      setNextPage(nextPageOf(cached.hasMore, cached.nextPage, cached.page));
      setHasMore(cached.hasMore);
      setGridLoading(false);
      setGridLoadingMore(false);
      setGridError('');
      return;
    }
    const ctrl = new AbortController();
    setGridLoading(true);
    setGridLoadingMore(false);
    setGridError('');
    setItems([]);
    setPage(1);
    setNextPage(null);
    setHasMore(false);
    fetchDramaCatalog(
      site,
      { page: 1, tid: activeTid, filters: filterParams },
      ctrl.signal,
    )
      .then((data) => {
        if (ctrl.signal.aborted) return;
        const hasMore = Boolean(data.hasMore);
        const np = nextPageOf(hasMore, data.nextPage, 1);
        setItems(data.items);
        setHasMore(hasMore);
        setPage(1);
        setNextPage(np);
        writePageCache(catalogPageCache, key, {
          items: data.items,
          page: 1,
          nextPage: np,
          hasMore,
        });
      })
      .catch((e: unknown) => {
        if (ctrl.signal.aborted) return;
        setGridError(e instanceof Error ? e.message : '片单加载失败');
      })
      .finally(() => {
        if (!ctrl.signal.aborted) setGridLoading(false);
      });
    return () => ctrl.abort();
  }, [
    site,
    mode,
    activeTid,
    filterParams,
    filterKey,
    listsLoading,
    listsError,
  ]);

  const loadMore = useCallback(() => {
    if (gridLoading || gridLoadingMore || !hasMore) return;
    const key = queryRef.current;
    const next = nextPage && nextPage > 0 ? nextPage : page + 1;
    setGridLoadingMore(true);
    fetchDramaCatalog(site, { page: next, tid: activeTid, filters: filterParams })
      .then((data) => {
        if (queryRef.current !== key) return;
        const merged = mergeCards(items, data.items);
        const nextHasMore = Boolean(data.hasMore);
        const np = nextPageOf(nextHasMore, data.nextPage, next);
        setItems(merged);
        setPage(next);
        setNextPage(np);
        setHasMore(nextHasMore);
        writePageCache(catalogPageCache, key, {
          items: merged,
          page: next,
          nextPage: np,
          hasMore: nextHasMore,
        });
      })
      .catch((e: unknown) => {
        if (queryRef.current !== key) return;
        setGridError(e instanceof Error ? e.message : '加载更多失败');
      })
      .finally(() => {
        // 查询切换后也要复位，否则新查询下「加载更多」会永久停在加载中
        setGridLoadingMore(false);
      });
  }, [
    site,
    activeTid,
    filterParams,
    items,
    page,
    nextPage,
    hasMore,
    gridLoading,
    gridLoadingMore,
  ]);

  const navRows = useMemo<DramaFilterItem[]>(() => {
    const rows = lists.classes.slice();
    if (activeTid && !rows.some((row) => row.id === activeTid)) {
      rows.unshift({ id: activeTid, title: activeRankTitle || '榜单' });
    }
    return rows;
  }, [lists.classes, activeTid, activeRankTitle]);

  const switchMode = (next: CatalogMode) => {
    if (!canFilter || next === mode) return;
    setMode(next);
  };

  const selectClass = (id: string) => {
    if (!id || id === activeTid) return;
    setActiveRankTitle('');
    setActiveTid(id);
  };

  const setFilterValue = (slot: number, value: string) => {
    setFilterValues((prev) => ({ ...prev, [String(slot)]: value }));
  };

  const openRankAll = (row: DramaFilterItem) => {
    if (!canFilter) return;
    setActiveRankTitle(row.title);
    setActiveTid(row.id);
    setFilterValues({});
    setMode('filter');
  };

  const submit = (event: FormEvent) => {
    event.preventDefault();
    const text = keyword.trim();
    if (text) onSearch(text);
  };

  return {
    keyword,
    setKeyword,
    lists,
    listsLoading,
    listsError,
    mode,
    switchMode,
    canFilter,
    navRows,
    activeTid,
    selectClass,
    visibleFilters,
    filterValues,
    setFilterValue,
    sections,
    items,
    gridLoading,
    gridLoadingMore,
    gridError,
    hasMore,
    loadMore,
    openRankAll,
    submit,
  };
}

function readPageCache(cache: Map<string, PagedCache>, key: string): PagedCache | null {
  const hit = cache.get(key);
  if (!hit) return null;
  if (Date.now() - hit.at > PAGE_CACHE_TTL) {
    cache.delete(key);
    return null;
  }
  return hit;
}

function writePageCache(
  cache: Map<string, PagedCache>,
  key: string,
  value: Omit<PagedCache, 'at'>,
) {
  cache.set(key, { ...value, at: Date.now() });
  capMap(cache);
}

function mergeCards(prev: DramaCard[], next: DramaCard[]) {
  const seen = new Set(prev.map((item) => item.id));
  return [...prev, ...next.filter((item) => !seen.has(item.id))];
}

export function useDramaRank(
  site: string,
  group: string,
  rank: string,
  filter = '',
) {
  const cacheKey = `${site}|${group}|${rank}|${filter}`;
  const [initial] = useState(() => readPageCache(rankPageCache, cacheKey));
  const [items, setItems] = useState<DramaCard[]>(initial?.items ?? []);
  const [page, setPage] = useState(initial?.page ?? 1);
  const [nextPage, setNextPage] = useState<number | null>(
    initial ? nextPageOf(initial.hasMore, initial.nextPage, initial.page) : null,
  );
  const [hasMore, setHasMore] = useState(initial?.hasMore ?? false);
  const [loading, setLoading] = useState(!initial);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState('');
  const sentinelRef = useRef<HTMLDivElement>(null);
  const moreCtrlRef = useRef<AbortController | null>(null);

  useEffect(() => {
    moreCtrlRef.current?.abort();
    setLoadingMore(false);
    // 从详情返回时直接复用缓存，避免列表清空导致滚动位置丢失
    const cached = readPageCache(rankPageCache, cacheKey);
    if (cached) {
      setItems(cached.items);
      setPage(cached.page);
      setNextPage(nextPageOf(cached.hasMore, cached.nextPage, cached.page));
      setHasMore(cached.hasMore);
      setError('');
      setLoading(false);
      return;
    }
    const ctrl = new AbortController();
    const load = async () => {
      setLoading(true);
      setError('');
      try {
        const data = await fetchDramaRank(site, group, rank, 1, ctrl.signal, filter);
        if (ctrl.signal.aborted) return;
        const hasMore = Boolean(data.hasMore);
        const np = nextPageOf(hasMore, data.nextPage, 1);
        setItems(data.items);
        setPage(1);
        setNextPage(np);
        setHasMore(hasMore);
        writePageCache(rankPageCache, cacheKey, {
          items: data.items,
          page: 1,
          nextPage: np,
          hasMore,
        });
      } catch (e: unknown) {
        if (ctrl.signal.aborted) return;
        setItems([]);
        setNextPage(null);
        setHasMore(false);
        setError(e instanceof Error ? e.message : '榜单加载失败');
      } finally {
        if (!ctrl.signal.aborted) setLoading(false);
      }
    };
    void load();
    return () => ctrl.abort();
  }, [cacheKey, site, group, rank, filter]);

  useEffect(() => () => moreCtrlRef.current?.abort(), []);

  const loadMore = useCallback(() => {
    if (loadingMore || !hasMore) return;
    const next = nextPage && nextPage > 0 ? nextPage : page + 1;
    moreCtrlRef.current?.abort();
    const ctrl = new AbortController();
    moreCtrlRef.current = ctrl;
    setLoadingMore(true);
    fetchDramaRank(site, group, rank, next, ctrl.signal, filter)
      .then((data) => {
        if (ctrl.signal.aborted) return;
        const merged = mergeCards(items, data.items);
        const nextHasMore = Boolean(data.hasMore) && data.items.length > 0;
        const np = nextPageOf(nextHasMore, data.nextPage, next);
        setItems(merged);
        setPage(next);
        setNextPage(np);
        setHasMore(nextHasMore);
        writePageCache(rankPageCache, cacheKey, {
          items: merged,
          page: next,
          nextPage: np,
          hasMore: nextHasMore,
        });
      })
      .catch((e: unknown) => {
        if (ctrl.signal.aborted) return;
        setError(e instanceof Error ? e.message : '加载更多失败');
      })
      .finally(() => {
        if (!ctrl.signal.aborted) setLoadingMore(false);
      });
  }, [site, group, rank, filter, cacheKey, page, nextPage, hasMore, loadingMore, items]);

  useEffect(() => {
    if (!hasMore) return;
    const el = sentinelRef.current;
    if (!el) return;
    const io = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) loadMore();
      },
      { root: el.closest('.app-push__body') || null, rootMargin: '160px' },
    );
    io.observe(el);
    return () => io.disconnect();
  }, [hasMore, loadMore, items.length]);

  return { items, loading, loadingMore, error, sentinelRef };
}

function pickRankFilters(data: DramaLists, group: string, rank: string): DramaFilterGroup[] {
  const grp = data.groups.find((g) => g.id === group) ?? data.groups[0];
  const found = grp?.ranks.find((r) => r.id === rank);
  return found?.filters?.filter((f) => f.items.length > 0) ?? [];
}

/** 榜单声明的筛选项（来自 /lists，带 10 分钟列表缓存）。 */
export function useDramaRankFilters(site: string, group: string, rank: string) {
  const [fetched, setFetched] = useState<{ key: string; filters: DramaFilterGroup[] } | null>(null);
  const reqKey = `${site}|${group}|${rank}`;

  useEffect(() => {
    if (readTimed(listsCache, site, LISTS_CACHE_TTL)) return;
    let disposed = false;
    fetchDramaLists(site)
      .then((data) => {
        if (disposed) return;
        writeTimed(listsCache, site, data);
        setFetched({ key: reqKey, filters: pickRankFilters(data, group, rank) });
      })
      .catch(() => {
        if (!disposed) setFetched({ key: reqKey, filters: [] });
      });
    return () => {
      disposed = true;
    };
  }, [site, group, rank, reqKey]);

  const cached = readTimed(listsCache, site, LISTS_CACHE_TTL);
  if (cached) return pickRankFilters(cached, group, rank);
  return fetched && fetched.key === reqKey ? fetched.filters : [];
}

export function useDramaSearch(
  site: string,
  initialQuery: string,
  onQueryChange?: (q: string) => void,
) {
  const initialKey = initialQuery ? `${site}|${initialQuery}` : '';
  const [input, setInput] = useState(initialQuery);
  const [query, setQuery] = useState(initialQuery);
  const [initial] = useState(() =>
    initialKey ? readPageCache(searchPageCache, initialKey) : null,
  );
  const [items, setItems] = useState<DramaCard[]>(initial?.items ?? []);
  const [page, setPage] = useState(initial?.page ?? 1);
  const [nextPage, setNextPage] = useState<number | null>(
    initial ? nextPageOf(initial.hasMore, initial.nextPage, initial.page) : null,
  );
  const [hasMore, setHasMore] = useState(initial?.hasMore ?? false);
  const [loading, setLoading] = useState(Boolean(initialQuery) && !initial);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState('');
  const [retryTick, setRetryTick] = useState(0);
  const moreCtrlRef = useRef<AbortController | null>(null);
  const seqRef = useRef(0);
  const queryRef = useRef(query);
  queryRef.current = query;

  // URL 中 q 变化（前进/后退、分享链接）时同步输入框与搜索词
  const lastInitRef = useRef({ site, q: initialQuery });
  useEffect(() => {
    if (lastInitRef.current.site === site && lastInitRef.current.q === initialQuery) return;
    lastInitRef.current = { site, q: initialQuery };
    setInput(initialQuery);
    setQuery(initialQuery);
  }, [site, initialQuery]);

  useEffect(() => {
    seqRef.current += 1;
    const seq = seqRef.current;
    moreCtrlRef.current?.abort();
    setLoadingMore(false);
    if (!query) {
      setItems([]);
      setPage(1);
      setNextPage(null);
      setHasMore(false);
      setError('');
      setLoading(false);
      return;
    }
    const key = `${site}|${query}`;
    // 从详情返回或命中缓存时直接复用上次搜索结果
    const cached = readPageCache(searchPageCache, key);
    if (cached) {
      setItems(cached.items);
      setPage(cached.page);
      setNextPage(nextPageOf(cached.hasMore, cached.nextPage, cached.page));
      setHasMore(cached.hasMore);
      setError('');
      setLoading(false);
      return;
    }
    const ctrl = new AbortController();
    const load = async () => {
      setLoading(true);
      setError('');
      try {
        const data = await fetchDramaSearch(site, query, 1, ctrl.signal);
        if (ctrl.signal.aborted || seq !== seqRef.current) return;
        const hasMore = Boolean(data.hasMore);
        const np = nextPageOf(hasMore, data.nextPage, 1);
        setItems(data.items);
        setPage(1);
        setNextPage(np);
        setHasMore(hasMore);
        writePageCache(searchPageCache, key, {
          items: data.items,
          page: 1,
          nextPage: np,
          hasMore,
        });
      } catch (e: unknown) {
        if (ctrl.signal.aborted || seq !== seqRef.current) return;
        setItems([]);
        setNextPage(null);
        setHasMore(false);
        setError(e instanceof Error ? e.message : '搜索失败');
      } finally {
        if (!ctrl.signal.aborted && seq === seqRef.current) setLoading(false);
      }
    };
    void load();
    return () => ctrl.abort();
  }, [site, query, retryTick]);

  useEffect(
    () => () => {
      seqRef.current += 1;
      moreCtrlRef.current?.abort();
    },
    [],
  );

  const clear = () => {
    seqRef.current += 1;
    moreCtrlRef.current?.abort();
    lastInitRef.current = { site, q: '' };
    setInput('');
    setQuery('');
    setItems([]);
    setPage(1);
    setNextPage(null);
    setHasMore(false);
    setError('');
    setLoading(false);
    setLoadingMore(false);
    onQueryChange?.('');
  };

  const retry = useCallback(() => {
    const currentQuery = queryRef.current;
    if (!currentQuery) return;
    searchPageCache.delete(`${site}|${currentQuery}`);
    moreCtrlRef.current?.abort();
    setError('');
    setRetryTick((n) => n + 1);
  }, [site]);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    const next = input.trim();
    if (!next) {
      clear();
      return;
    }
    if (next === queryRef.current) retry();
    else setQuery(next);
    lastInitRef.current = { site, q: next };
    onQueryChange?.(next);
  };

  const loadMore = () => {
    if (loadingMore || loading || !query || !hasMore) return;
    const seq = seqRef.current;
    const next = nextPage && nextPage > 0 ? nextPage : page + 1;
    const key = `${site}|${query}`;
    moreCtrlRef.current?.abort();
    const ctrl = new AbortController();
    moreCtrlRef.current = ctrl;
    setLoadingMore(true);
    setError('');
    fetchDramaSearch(site, query, next, ctrl.signal)
      .then((data) => {
        if (ctrl.signal.aborted || seq !== seqRef.current || queryRef.current !== query) return;
        const merged = mergeCards(items, data.items);
        const hasMore = Boolean(data.hasMore);
        const np = nextPageOf(hasMore, data.nextPage, next);
        setItems(merged);
        setPage(next);
        setNextPage(np);
        setHasMore(hasMore);
        writePageCache(searchPageCache, key, {
          items: merged,
          page: next,
          nextPage: np,
          hasMore,
        });
      })
      .catch((e: unknown) => {
        if (ctrl.signal.aborted || seq !== seqRef.current) return;
        setError(e instanceof Error ? e.message : '加载更多失败');
      })
      .finally(() => {
        if (seq === seqRef.current) setLoadingMore(false);
      });
  };

  return {
    input,
    setInput,
    query,
    items,
    loading,
    loadingMore,
    hasMore,
    error,
    submit,
    clear,
    retry,
    loadMore,
  };
}

export function useDramaDetail(site: string, card: DramaCard) {
  const [activeCard, setActiveCard] = useState(card);
  useEffect(() => {
    setActiveCard(card);
  }, [site, card]);
  const cacheKey = `${site}|${activeCard.id}`;
  const cached = readTimed(detailCache, cacheKey, DETAIL_CACHE_TTL);
  const initialCurrent = (() => {
    if (!cached) return null;
    const lastId = lastEpisodeCache.get(cacheKey);
    if (!lastId) return null;
    return (
      cached.episodes.find((ep) => ep.id === lastId && !ep.disabled) ?? null
    );
  })();
  const [detail, setDetail] = useState<DramaSeries | null>(cached ?? null);
  const [current, setCurrent] = useState<DramaEpisode | null>(initialCurrent);
  const [loading, setLoading] = useState(!cached);
  const [error, setError] = useState('');

  useEffect(() => {
    setCurrent(null);
    const hit = readTimed(detailCache, cacheKey, DETAIL_CACHE_TTL);
    if (hit) {
      setDetail(hit);
      setLoading(false);
      setError('');
      const lastId = lastEpisodeCache.get(cacheKey);
      if (lastId) {
        const ep = hit.episodes.find(
          (item) => item.id === lastId && !item.disabled,
        );
        if (ep) setCurrent(ep);
      }
      return;
    }
    const ctrl = new AbortController();
    setDetail(null);
    const load = async () => {
      setLoading(true);
      setError('');
      try {
        const data = await fetchDramaSeries(site, activeCard.id, ctrl.signal);
        if (ctrl.signal.aborted) return;
        writeTimed(detailCache, cacheKey, data);
        setDetail(data);
        const lastId = lastEpisodeCache.get(cacheKey);
        if (lastId) {
          const ep = data.episodes.find(
            (item) => item.id === lastId && !item.disabled,
          );
          if (ep) setCurrent(ep);
        }
      } catch (e: unknown) {
        if (ctrl.signal.aborted) return;
        setError(e instanceof Error ? e.message : '详情加载失败');
      } finally {
        if (!ctrl.signal.aborted) setLoading(false);
      }
    };
    void load();
    return () => ctrl.abort();
  }, [site, activeCard.id, cacheKey]);

  const play = (episode: DramaEpisode) => {
    if (episode.disabled || !episode.id) return;
    lastEpisodeCache.set(cacheKey, episode.id);
    capMap(lastEpisodeCache);
    setCurrent(episode);
  };

  const seasonMap = new Map<string, DramaCard>();
  for (const s of detail?.seasons ?? []) {
    if (s && s.id && !seasonMap.has(s.id)) seasonMap.set(s.id, s);
  }
  const seasons = Array.from(seasonMap.values());

  const selectSeason = (season: DramaCard) => {
    if (season.id && season.id !== activeCard.id) setActiveCard(season);
  };

  return { detail, current, loading, error, play, seasons, activeSeasonId: activeCard.id, selectSeason };
}
