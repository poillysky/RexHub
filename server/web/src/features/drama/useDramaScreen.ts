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

export function useDramaSites() {
  // 所有 Tab 都会挂载：远离的短剧页不发请求，避免冷启动时串行拉起插件
  const visible = useTabPaneVisible();
  const [sites, setSites] = useState<DramaSite[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');

  useEffect(() => {
    if (!visible) return;
    const ctrl = new AbortController();
    const load = async (silent = false) => {
      if (!silent) setLoading(true);
      setError('');
      try {
        const items = await fetchDramaSites(ctrl.signal);
        if (!ctrl.signal.aborted) setSites(items.filter((item) => item.enabled));
      } catch (e: unknown) {
        if (ctrl.signal.aborted) return;
        setError(e instanceof Error ? e.message : '短剧站点加载失败');
      } finally {
        if (!ctrl.signal.aborted && !silent) setLoading(false);
      }
    };
    void load();
    const refresh = () => void load(true);
    window.addEventListener('rexhub:shortdrama-sites', refresh);
    window.addEventListener('focus', refresh);
    return () => {
      ctrl.abort();
      window.removeEventListener('rexhub:shortdrama-sites', refresh);
      window.removeEventListener('focus', refresh);
    };
  }, [visible]);

  return { sites, loading, error };
}

export function useDramaCatalog(site: string, onSearch: (q: string) => void) {
  const [keyword, setKeyword] = useState('');
  const [lists, setLists] = useState<DramaLists>(EMPTY_LISTS);
  const [listsLoading, setListsLoading] = useState(true);
  const [listsError, setListsError] = useState('');
  const [mode, setMode] = useState<CatalogMode>('shelf');
  const [activeTid, setActiveTid] = useState('');
  const [activeRankTitle, setActiveRankTitle] = useState('');
  const [filterValues, setFilterValues] = useState<Record<string, string>>({});
  const [sections, setSections] = useState<RankSection[]>([]);
  const [items, setItems] = useState<DramaCard[]>([]);
  const [page, setPage] = useState(1);
  const [hasMore, setHasMore] = useState(false);
  const [gridLoading, setGridLoading] = useState(false);
  const [gridLoadingMore, setGridLoadingMore] = useState(false);
  const [gridError, setGridError] = useState('');
  const queryRef = useRef('');

  const rankRows = useMemo<DramaFilterItem[]>(() => {
    if (lists.rankings.length > 0) return lists.rankings;
    return (lists.groups[0]?.ranks ?? []).map((rank) => ({
      id: rank.id,
      title: rank.title,
    }));
  }, [lists]);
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
    () =>
      visibleFilters
        .map(({ group, index }) => ({
          key: group.key || '',
          slot: index,
          value: filterValues[String(index)] || '',
        }))
        .filter((item) => item.key && item.value),
    [visibleFilters, filterValues],
  );

  const filterKey = filterParams
    .map((item) => `${item.key}@${item.slot}=${item.value}`)
    .join('&');
  queryRef.current = `${site}|${activeTid}|${filterKey}`;

  useEffect(() => {
    const ctrl = new AbortController();
    setListsLoading(true);
    setListsError('');
    setLists(EMPTY_LISTS);
    setMode('shelf');
    setActiveTid('');
    setActiveRankTitle('');
    setFilterValues({});
    setSections([]);
    setItems([]);
    setPage(1);
    setHasMore(false);
    setGridError('');

    const load = async () => {
      try {
        const data = await fetchDramaLists(site, ctrl.signal);
        if (ctrl.signal.aborted) return;
        setLists(data);
        setActiveTid(data.classes[0]?.id ?? data.rankings[0]?.id ?? '');
        setMode(
          data.rankings.length > 0 || data.classes.length === 0
            ? 'shelf'
            : 'filter',
        );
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

  useEffect(() => {
    if (mode !== 'shelf' || listsLoading || listsError) return;
    const ctrl = new AbortController();
    const rows = rankRows.slice();
    // 榜单不足 3 行时用分类补货架（对齐参考项目）
    if (rows.length < SHELF_MIN_ROWS) {
      for (const cls of lists.classes) {
        if (rows.length >= SHELF_MIN_ROWS) break;
        if (!rows.some((row) => row.id === cls.id)) rows.push(cls);
      }
    }
    if (rows.length === 0) {
      setSections([]);
      return;
    }
    setSections(
      rows.map((row) => ({
        id: row.id,
        group: shelfGroup,
        title: row.title,
        items: [],
        loading: true,
        error: '',
      })),
    );
    void Promise.all(
      rows.map(async (row) => {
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
  }, [
    site,
    mode,
    rankRows,
    lists.classes,
    listsLoading,
    listsError,
    shelfGroup,
  ]);

  useEffect(() => {
    if (mode !== 'filter' || listsLoading || listsError) return;
    const ctrl = new AbortController();
    setGridLoading(true);
    setGridLoadingMore(false);
    setGridError('');
    setItems([]);
    setPage(1);
    setHasMore(false);
    fetchDramaCatalog(
      site,
      { page: 1, tid: activeTid, filters: filterParams },
      ctrl.signal,
    )
      .then((data) => {
        if (ctrl.signal.aborted) return;
        setItems(data.items);
        setHasMore(Boolean(data.hasMore));
        setPage(1);
      })
      .catch((e: unknown) => {
        if (ctrl.signal.aborted) return;
        setGridError(e instanceof Error ? e.message : '片单加载失败');
      })
      .finally(() => {
        if (!ctrl.signal.aborted) setGridLoading(false);
      });
    return () => ctrl.abort();
  }, [site, mode, activeTid, filterParams, listsLoading, listsError]);

  const loadMore = useCallback(() => {
    if (gridLoading || gridLoadingMore || !hasMore) return;
    const key = queryRef.current;
    const next = page + 1;
    setGridLoadingMore(true);
    fetchDramaCatalog(site, { page: next, tid: activeTid, filters: filterParams })
      .then((data) => {
        if (queryRef.current !== key) return;
        setItems((prev) => mergeCards(prev, data.items));
        setPage(next);
        setHasMore(Boolean(data.hasMore));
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
    page,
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

type PagedCache = {
  items: DramaCard[];
  page: number;
  hasMore: boolean;
  at: number;
};

const PAGE_CACHE_TTL = 5 * 60 * 1000;
const rankPageCache = new Map<string, PagedCache>();
const searchPageCache = new Map<string, PagedCache>();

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
}

function mergeCards(prev: DramaCard[], next: DramaCard[]) {
  const seen = new Set(prev.map((item) => item.id));
  return [...prev, ...next.filter((item) => !seen.has(item.id))];
}

export function useDramaRank(site: string, group: string, rank: string) {
  const cacheKey = `${site}|${group}|${rank}`;
  const [initial] = useState(() => readPageCache(rankPageCache, cacheKey));
  const [items, setItems] = useState<DramaCard[]>(initial?.items ?? []);
  const [page, setPage] = useState(initial?.page ?? 1);
  const [hasMore, setHasMore] = useState(initial?.hasMore ?? false);
  const [loading, setLoading] = useState(!initial);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState('');
  const sentinelRef = useRef<HTMLDivElement>(null);
  const moreCtrlRef = useRef<AbortController | null>(null);

  useEffect(() => {
    // 从详情返回时直接复用缓存，避免列表清空导致滚动位置丢失
    const cached = readPageCache(rankPageCache, cacheKey);
    if (cached) {
      setItems(cached.items);
      setPage(cached.page);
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
        const data = await fetchDramaRank(site, group, rank, 1, ctrl.signal);
        if (ctrl.signal.aborted) return;
        setItems(data.items);
        setPage(1);
        setHasMore(Boolean(data.hasMore));
        writePageCache(rankPageCache, cacheKey, {
          items: data.items,
          page: 1,
          hasMore: Boolean(data.hasMore),
        });
      } catch (e: unknown) {
        if (ctrl.signal.aborted) return;
        setItems([]);
        setHasMore(false);
        setError(e instanceof Error ? e.message : '榜单加载失败');
      } finally {
        if (!ctrl.signal.aborted) setLoading(false);
      }
    };
    void load();
    return () => ctrl.abort();
  }, [cacheKey, site, group, rank]);

  useEffect(() => () => moreCtrlRef.current?.abort(), []);

  const loadMore = useCallback(() => {
    if (loadingMore || !hasMore) return;
    const next = page + 1;
    moreCtrlRef.current?.abort();
    const ctrl = new AbortController();
    moreCtrlRef.current = ctrl;
    setLoadingMore(true);
    fetchDramaRank(site, group, rank, next, ctrl.signal)
      .then((data) => {
        if (ctrl.signal.aborted) return;
        const merged = mergeCards(items, data.items);
        const nextHasMore = Boolean(data.hasMore) && data.items.length > 0;
        setItems(merged);
        setPage(next);
        setHasMore(nextHasMore);
        writePageCache(rankPageCache, cacheKey, {
          items: merged,
          page: next,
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
  }, [site, group, rank, cacheKey, page, hasMore, loadingMore, items]);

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

export function useDramaSearch(site: string, initialQuery: string) {
  const cacheKey = initialQuery ? `${site}|${initialQuery}` : '';
  const [input, setInput] = useState(initialQuery);
  const [query, setQuery] = useState(initialQuery);
  const [initial] = useState(() =>
    cacheKey ? readPageCache(searchPageCache, cacheKey) : null,
  );
  const [items, setItems] = useState<DramaCard[]>(initial?.items ?? []);
  const [page, setPage] = useState(initial?.page ?? 1);
  const [hasMore, setHasMore] = useState(initial?.hasMore ?? false);
  const [loading, setLoading] = useState(Boolean(initialQuery) && !initial);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState('');
  const moreCtrlRef = useRef<AbortController | null>(null);

  useEffect(() => {
    if (!query) return;
    const key = `${site}|${query}`;
    // 从详情返回时复用上次搜索结果
    const cached = readPageCache(searchPageCache, key);
    if (cached) {
      setItems(cached.items);
      setPage(cached.page);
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
        if (ctrl.signal.aborted) return;
        setItems(data.items);
        setPage(1);
        setHasMore(data.hasMore);
        writePageCache(searchPageCache, key, {
          items: data.items,
          page: 1,
          hasMore: data.hasMore,
        });
      } catch (e: unknown) {
        if (ctrl.signal.aborted) return;
        setItems([]);
        setHasMore(false);
        setError(e instanceof Error ? e.message : '搜索失败');
      } finally {
        if (!ctrl.signal.aborted) setLoading(false);
      }
    };
    void load();
    return () => ctrl.abort();
  }, [site, query]);

  useEffect(() => () => moreCtrlRef.current?.abort(), []);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    const next = input.trim();
    if (!next) {
      setQuery('');
      setItems([]);
      setPage(1);
      setHasMore(false);
      setError('');
      setLoading(false);
      return;
    }
    setQuery(next);
  };

  const loadMore = () => {
    if (loadingMore || !query || !hasMore) return;
    const next = page + 1;
    const key = `${site}|${query}`;
    moreCtrlRef.current?.abort();
    const ctrl = new AbortController();
    moreCtrlRef.current = ctrl;
    setLoadingMore(true);
    setError('');
    fetchDramaSearch(site, query, next, ctrl.signal)
      .then((data) => {
        if (ctrl.signal.aborted) return;
        const merged = mergeCards(items, data.items);
        setItems(merged);
        setPage(next);
        setHasMore(data.hasMore);
        writePageCache(searchPageCache, key, {
          items: merged,
          page: next,
          hasMore: data.hasMore,
        });
      })
      .catch((e: unknown) => {
        if (ctrl.signal.aborted) return;
        setError(e instanceof Error ? e.message : '加载更多失败');
      })
      .finally(() => {
        if (!ctrl.signal.aborted) setLoadingMore(false);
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
    loadMore,
  };
}

export function useDramaDetail(site: string, card: DramaCard) {
  const [detail, setDetail] = useState<DramaSeries | null>(null);
  const [current, setCurrent] = useState<DramaEpisode | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');

  useEffect(() => {
    const ctrl = new AbortController();
    const load = async () => {
      setLoading(true);
      setError('');
      setCurrent(null);
      try {
        const data = await fetchDramaSeries(site, card.id, ctrl.signal);
        if (!ctrl.signal.aborted) setDetail(data);
      } catch (e: unknown) {
        if (ctrl.signal.aborted) return;
        setError(e instanceof Error ? e.message : '详情加载失败');
      } finally {
        if (!ctrl.signal.aborted) setLoading(false);
      }
    };
    void load();
    return () => ctrl.abort();
  }, [site, card.id]);

  const play = (episode: DramaEpisode) => setCurrent(episode);

  return { detail, current, loading, error, play };
}
