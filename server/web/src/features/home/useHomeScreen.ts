'use client';

import {
  startTransition,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type RefObject,
} from 'react';
import { useInfiniteQuery } from '@tanstack/react-query';
import {
  DEFAULT_MATCH_MODE,
  DEFAULT_SORT_TYPE,
  SEARCH_KEYWORD_LENGTH_MIN,
  BROWSE_LATEST_MAX,
  BROWSE_LATEST_PAGE_SIZE,
  SCOPE_PAGE_SIZE,
  normalizeFilterSize,
  normalizeFilterTime,
  normalizeMatchMode,
  normalizeSortType,
} from '@/config/search';
import {
  fetchBrowse,
  fetchScopeSearch,
  type ScopeSearchItem,
  type ScopeSearchSource,
} from '@/lib/api';
import type {
  FilterSize,
  FilterTime,
  MatchMode,
  ResourceItem,
  SortType,
} from '@/types/resource';
import type { FeedSource } from '@/lib/mixedSearch';
import type { P115SaveSource } from '@/lib/api';
import { useTabNavigation } from '@/shell';
import { requestSettingsIntent } from '@/features/settings/settingsIntent';
import { useStackCover } from '@/hooks/useStackCover';
import { clearSaveSource } from '@/lib/p115Source';
import {
  parseMakerKindParam,
  parseSaveSourceParam,
} from '@/lib/p115SaveParam';
import {
  usePullToRefresh,
  finishPullToRefresh,
} from '@/hooks/usePullToRefresh';
import type { SearchScope } from './SourceSwitch';
import {
  syncDetailUrl,
  syncSaveSourceUrl,
  syncSearchUrl,
  type HomeMode,
} from './urlSync';
import {
  NAV_EVENT,
  navDepth,
  navPush,
  rememberTabUrl,
} from '@/shell/nav/urlNav';

const MOVIE_SOURCE_IDS = new Set<ScopeSearchSource>([
  'bitmagnet',
  'cloudsaver',
  'p2psearch',
]);
const MAKER_SOURCE_IDS = new Set<ScopeSearchSource>([
  'avdb',
  'bitmagnet',
  'sehuatang',
  'p2psearch',
]);

/** URL 里的来源筛选参数归一：非法值或与当前范围不匹配时回退「全部」。 */
function normalizeSearchSource(
  raw: string | null,
  scope: SearchScope,
): ScopeSearchSource | 'all' {
  const value = (raw || '').trim() as ScopeSearchSource;
  const allowed = scope === 'maker' ? MAKER_SOURCE_IDS : MOVIE_SOURCE_IDS;
  return allowed.has(value) ? value : 'all';
}

/** 详情页地址（保留当前搜索条件，只替换 detail/ds） */
function detailHref(hash: string, source: FeedSource): string {
  const url = new URL(window.location.href);
  url.searchParams.set('detail', hash);
  if (source === 'bitmagnet') url.searchParams.set('ds', 'bitmagnet');
  else url.searchParams.delete('ds');
  return `${url.pathname}${url.search}${url.hash}`;
}

export type HomeScreenState = ReturnType<typeof useHomeScreen>;

/** DOM 引用由渲染方持有，避免 ref 混进状态对象后被跨组件传递 */
export type HomeScreenRefs = {
  scrollBodyRef: RefObject<HTMLDivElement | null>;
  sentinelRef: RefObject<HTMLDivElement | null>;
};

export function useHomeScreen({ scrollBodyRef, sentinelRef }: HomeScreenRefs) {
  const tabCtx = useTabNavigation();
  const activeTab = tabCtx?.activeTab;
  const tabReselect = tabCtx?.tabReselect ?? 0;
  const reselectTab = tabCtx?.reselectTab ?? null;
  const lastReselectRef = useRef(tabReselect);
  const [mode, setMode] = useState<HomeMode>('landing');
  const [draft, setDraft] = useState('');
  const [keyword, setKeyword] = useState('');
  const [browsing, setBrowsing] = useState(false);
  const [sortType, setSortType] = useState<SortType>(DEFAULT_SORT_TYPE);
  const [matchMode, setMatchMode] = useState<MatchMode>(DEFAULT_MATCH_MODE);
  const [filterTime, setFilterTime] = useState<FilterTime>('all');
  const [filterSize, setFilterSize] = useState<FilterSize>('all');
  const [msg, setMsg] = useState('');
  const [pasteOpen, setPasteOpenState] = useState(false);
  const pasteOpenRef = useRef(false);
  const overlayBackRef = useRef(false);
  const [boardsOpen, setBoardsOpen] = useState(false);
  const [detailHash, setDetailHash] = useState<string | null>(null);
  const [detailSource, setDetailSource] = useState<FeedSource>('sehua');
  const [scopeItem, setScopeItem] = useState<ScopeSearchItem | null>(null);
  const [reloadToken, setReloadToken] = useState(0);
  const [searchRegion, setSearchRegion] = useState<string | null>(null);
  const [searchScope, setSearchScope] = useState<SearchScope>('movie');
  const [searchSource, setSearchSource] = useState<ScopeSearchSource | 'all'>(
    'all',
  );
  /** 当前搜索结果转存落点：影视/片商详情跳转继承对应目录，首页直接搜索进搜索目录 */
  const [resultSaveSource, setResultSaveSource] =
    useState<P115SaveSource>('search');
  const [resultKindHint, setResultKindHint] = useState<string | undefined>();
  const overlayOpen = Boolean(detailHash || scopeItem || pasteOpen || boardsOpen);
  const mainCover = useStackCover(
    overlayOpen,
    'home-main',
    'home-stack-main',
  );
  const hydrated = useRef(false);
  const skipUrlWrite = useRef(false);
  // 回落地页时 closeDetail 会触发 history.back()，这一次 popstate 不再从旧 URL 恢复搜索态
  const skipPopSearch = useRef(false);

  const setPasteOpen = useCallback((next: boolean) => {
    if (next) {
      if (pasteOpenRef.current) return;
      try {
        window.history.pushState(
          {
            ...((window.history.state as Record<string, unknown> | null) || {}),
            rxhOverlay: 'paste',
            __navDepth: navDepth() + 1,
          },
          '',
        );
      } catch {
        /* ignore */
      }
      pasteOpenRef.current = true;
      setPasteOpenState(true);
      return;
    }
    if (!pasteOpenRef.current) return;
    const marker = (window.history.state as Record<string, unknown> | null)
      ?.rxhOverlay;
    if (marker === 'paste' && navDepth() > 0) {
      if (overlayBackRef.current) return;
      overlayBackRef.current = true;
      window.history.back();
      return;
    }
    pasteOpenRef.current = false;
    setPasteOpenState(false);
  }, []);

  // iOS 下拉刷新：仅列表态（results）启用，刷新时换 key 重拉第一页
  usePullToRefresh({
    scrollRef: scrollBodyRef,
    disabled: mode !== 'results' || Boolean(detailHash || scopeItem),
    onRefresh: () => {
      setReloadToken((n) => n + 1);
    },
  });

  const openSehualDetail = useCallback((hash: string) => {
    setDetailSource('sehua');
    setDetailHash(hash);
    const next = detailHref(hash, 'sehua');
    if (
      `${window.location.pathname}${window.location.search}${window.location.hash}` !==
      next
    ) {
      navPush(next);
    }
  }, []);

  const closeDetail = useCallback(() => {
    const hasDetail = Boolean(
      new URLSearchParams(window.location.search).get('detail'),
    );
    // 详情是压栈打开的：返回上一层由浏览器历史处理
    if (hasDetail && navDepth() > 0) {
      window.history.back();
      return;
    }
    setDetailHash(null);
    setScopeItem(null);
    syncDetailUrl(null);
  }, []);

  const onSearchScopeChange = useCallback((next: SearchScope) => {
    setSearchScope(next);
    setSearchSource('all');
    setResultSaveSource('search');
    setResultKindHint(undefined);
    try {
      clearSaveSource();
    } catch {
      /* ignore */
    }
    scrollBodyRef.current?.scrollTo({ top: 0 });
  }, [scrollBodyRef]);

  const onSearchSourceChange = useCallback(
    (next: ScopeSearchSource | 'all') => {
      setSearchSource(next);
      scrollBodyRef.current?.scrollTo({ top: 0 });
    },
    [scrollBodyRef],
  );

  const openScopeDetail = useCallback((item: ScopeSearchItem) => {
    // 只有 Bitmagnet 与色花堂有本地 hash 详情；AVDB / CloudSaver / P2P Search 走聚合条目详情
    if (
      item.hash &&
      (item.source === 'bitmagnet' || item.source === 'sehuatang')
    ) {
      const src: FeedSource =
        item.source === 'bitmagnet' ? 'bitmagnet' : 'sehua';
      setDetailSource(src);
      setDetailHash(item.hash);
      setScopeItem(null);
      const next = detailHref(item.hash, src);
      if (
        `${window.location.pathname}${window.location.search}${window.location.hash}` !==
        next
      ) {
        navPush(next);
      }
      return;
    }
    setScopeItem(item);
    // 聚合条目详情压一层历史，系统返回可关闭详情而不是直接离开当前页
    try {
      const url = `${window.location.pathname}${window.location.search}${window.location.hash}`;
      navPush(url);
    } catch {
      /* ignore */
    }
  }, []);

  const closeScopeDetail = useCallback(() => {
    if (navDepth() > 0) {
      try {
        window.history.back();
        return;
      } catch {
        /* ignore */
      }
    }
    setScopeItem(null);
  }, []);

  /** 快捷解压：切到「更多」并直达 115 面板的解压页签 */
  const openP115Extract = useCallback(() => {
    tabCtx?.scrollToTab('/settings', { reset: false });
    requestSettingsIntent({ panel: 'p115', p115Tab: 'extract' });
  }, [tabCtx]);

  /** 打开板块：记录入口深度，退出时可一次跳过中间 #boards 层 */
  const openBoards = useCallback(() => {
    const baseDepth = navDepth();
    try {
      navPush('#boards');
      window.history.replaceState(
        { ...window.history.state, boardsBaseDepth: baseDepth },
        '',
      );
    } catch {
      /* ignore */
    }
    setBoardsOpen(true);
  }, []);

  const retrySearch = useCallback(() => {
    setReloadToken((n) => n + 1);
  }, []);

  const goLanding = useCallback(() => {
    pasteOpenRef.current = false;
    startTransition(() => {
      setMode('landing');
      setDraft('');
      setKeyword('');
      setBrowsing(false);
      setSearchRegion(null);
      setSearchScope('movie');
      setSearchSource('all');
      setResultSaveSource('search');
      setResultKindHint(undefined);
      setBoardsOpen(false);
      setPasteOpenState(false);
      setDetailHash(null);
      setScopeItem(null);
    });
    try {
      const state = window.history.state as Record<string, unknown> | null;
      const baseDepth =
        typeof state?.boardsBaseDepth === 'number'
          ? state.boardsBaseDepth
          : null;
      const delta = baseDepth === null ? 0 : navDepth() - baseDepth;
      // 一次退回板块入口（应用内同文档历史），中间 #boards 都落在前进方向，后退不会重入
      if (window.location.hash === '#boards' && baseDepth !== null && delta >= 1) {
        window.history.go(-delta);
        return;
      }
    } catch {
      /* ignore */
    }
    const hasDetail = Boolean(
      new URLSearchParams(window.location.search).get('detail'),
    );
    if (hasDetail && navDepth() > 0) skipPopSearch.current = true;
    closeDetail();
    try {
      const url = new URL(window.location.href);
      const nextState = {
        ...((window.history.state as Record<string, unknown> | null) || {}),
      };
      delete nextState.rxhOverlay;
      delete nextState.boardsBaseDepth;
      window.history.replaceState(
        nextState,
        '',
        `${url.pathname}${url.search}`,
      );
    } catch {
      /* ignore */
    }
    try {
      clearSaveSource();
    } catch {
      /* ignore */
    }
  }, [closeDetail]);

  useEffect(() => {
    if (hydrated.current) return;
    hydrated.current = true;
    try {
      const staleOverlay = (window.history.state as Record<string, unknown> | null)
        ?.rxhOverlay;
      if (staleOverlay) {
        const cleanState = {
          ...(window.history.state as Record<string, unknown>),
        };
        delete cleanState.rxhOverlay;
        window.history.replaceState(cleanState, '');
      }
      const sp = new URLSearchParams(window.location.search);
      const kw = (sp.get('keyword') || '').trim();
      const browse = sp.get('browse') === '1';
      const detail = sp.get('detail');
      const ds = sp.get('ds') === 'bitmagnet' ? 'bitmagnet' : 'sehua';
      // 兼容旧链接 src=sehua / src=bitmagnet
      const scope: SearchScope =
        sp.get('scope') === 'maker' || sp.get('src') === 'sehua'
          ? 'maker'
          : 'movie';
      skipUrlWrite.current = true;
      if (kw.length >= SEARCH_KEYWORD_LENGTH_MIN) {
        // 挂载时一次性从 URL 恢复状态（SSR 后只能 post-mount 同步）
        // eslint-disable-next-line react-hooks/set-state-in-effect
        setDraft(kw);
        setKeyword(kw);
        setBrowsing(false);
        setSortType(normalizeSortType(sp.get('sortType')));
        setMatchMode(normalizeMatchMode(sp.get('matchMode')));
        setFilterTime(normalizeFilterTime(sp.get('filterTime')));
        setFilterSize(normalizeFilterSize(sp.get('filterSize')));
        setSearchRegion(sp.get('region')?.trim() || null);
        setSearchScope(scope);
        setSearchSource(normalizeSearchSource(sp.get('ss'), scope));
        setResultSaveSource(parseSaveSourceParam(sp.get('saveSrc')));
        setResultKindHint(parseMakerKindParam(sp.get('mk')));
        setMode('results');
      } else if (browse) {
        setDraft('');
        setKeyword('');
        setBrowsing(true);
        setSearchScope('movie');
        setSearchSource('all');
        setResultSaveSource('search');
        setResultKindHint(undefined);
        setMode('results');
      }
      if (detail) {
        setDetailSource(ds);
        setDetailHash(decodeURIComponent(detail));
        if (kw.length < SEARCH_KEYWORD_LENGTH_MIN && !browse) {
          setMode('results');
          setBrowsing(true);
        }
      }
      if (window.location.hash === '#boards') {
        // 深链 /#boards：先垫一个无 hash 的历史层，返回时可自然关闭板块
        const baseDepth = navDepth();
        window.history.replaceState(
          { __navDepth: baseDepth },
          '',
          `${window.location.pathname}${window.location.search}`,
        );
        navPush('#boards');
        window.history.replaceState(
          { ...window.history.state, boardsBaseDepth: baseDepth },
          '',
        );
        setBoardsOpen(true);
      }
      queueMicrotask(() => {
        skipUrlWrite.current = false;
      });
    } catch {
      skipUrlWrite.current = false;
    }
  }, []);

  useEffect(() => {
    // 板块、详情与搜索条件都跟地址栏同步：前进/返回时状态一致
    const onPop = () => {
      overlayBackRef.current = false;
      const state = (window.history.state as Record<string, unknown> | null) || {};
      const targetOverlay = state.rxhOverlay === 'paste' ? 'paste' : null;
      // 系统后退关闭浮层时不继续回退搜索/详情状态；前进回到浮层历史项时恢复浮层
      if (pasteOpenRef.current) {
        if (targetOverlay !== 'paste') {
          pasteOpenRef.current = false;
          setPasteOpenState(false);
        }
        return;
      }
      if (targetOverlay === 'paste') {
        pasteOpenRef.current = true;
        setPasteOpenState(true);
        return;
      }

      setBoardsOpen(window.location.hash === '#boards');
      const sp = new URLSearchParams(window.location.search);
      const detail = sp.get('detail');
      if (detail) {
        setDetailSource(sp.get('ds') === 'bitmagnet' ? 'bitmagnet' : 'sehua');
        setDetailHash(decodeURIComponent(detail));
        setScopeItem(null);
      } else {
        setDetailHash(null);
        setScopeItem(null);
      }
      const skipSearchRestore = skipPopSearch.current;
      skipPopSearch.current = false;
      if (skipSearchRestore) return;

      const kw = (sp.get('keyword') || '').trim();
      const browse = sp.get('browse') === '1';
      const scope: SearchScope =
        sp.get('scope') === 'maker' || sp.get('src') === 'sehua'
          ? 'maker'
          : 'movie';
      if (kw.length >= SEARCH_KEYWORD_LENGTH_MIN) {
        setDraft(kw);
        setKeyword(kw);
        setBrowsing(false);
        setSortType(normalizeSortType(sp.get('sortType')));
        setMatchMode(normalizeMatchMode(sp.get('matchMode')));
        setFilterTime(normalizeFilterTime(sp.get('filterTime')));
        setFilterSize(normalizeFilterSize(sp.get('filterSize')));
        setSearchRegion(sp.get('region')?.trim() || null);
        setSearchScope(scope);
        setSearchSource(normalizeSearchSource(sp.get('ss'), scope));
        setResultSaveSource(parseSaveSourceParam(sp.get('saveSrc')));
        setResultKindHint(parseMakerKindParam(sp.get('mk')));
        setMode('results');
      } else if (browse) {
        setDraft('');
        setKeyword('');
        setBrowsing(true);
        setSearchScope('movie');
        setSearchSource('all');
        setResultSaveSource('search');
        setResultKindHint(undefined);
        setMode('results');
      } else if (!detail) {
        // 返回到没有搜索参数的落地页
        setDraft('');
        setKeyword('');
        setBrowsing(false);
        setSearchRegion(null);
        setSearchScope('movie');
        setSearchSource('all');
        setResultSaveSource('search');
        setResultKindHint(undefined);
        setMode('landing');
      }
    };
    window.addEventListener('popstate', onPop);
    return () => window.removeEventListener('popstate', onPop);
  }, []);

  // navPush（切 Tab、打开其他子页）时直接收起浮层并去掉新历史项上的浮层标记
  useEffect(() => {
    const onNav = () => {
      if (!pasteOpenRef.current) return;
      pasteOpenRef.current = false;
      setPasteOpenState(false);
      const nextState = {
        ...((window.history.state as Record<string, unknown> | null) || {}),
      };
      delete nextState.rxhOverlay;
      window.history.replaceState(nextState, '');
    };
    window.addEventListener(NAV_EVENT, onNav);
    return () => window.removeEventListener(NAV_EVENT, onNav);
  }, []);

  useEffect(() => {
    if (!hydrated.current || skipUrlWrite.current) return;
    if (activeTab !== '/') return;
    syncSearchUrl({
      mode,
      keyword,
      browsing,
      sortType,
      matchMode,
      filterTime,
      filterSize,
      region: searchRegion,
      searchScope,
      searchSource,
      saveSource: resultSaveSource,
      kindHint: resultKindHint,
    });
  }, [
    activeTab,
    mode,
    keyword,
    browsing,
    sortType,
    matchMode,
    filterTime,
    filterSize,
    searchRegion,
    searchScope,
    searchSource,
    resultSaveSource,
    resultKindHint,
  ]);

  // 切 Tab 再回来时，恢复首页当前所在的地址（含详情 / 板块）
  useEffect(() => {
    if (activeTab !== '/') return;
    rememberTabUrl(
      '/',
      `${window.location.pathname}${window.location.search}${window.location.hash}`,
    );
  });

  useEffect(() => {
    if (tabReselect === lastReselectRef.current) return;
    // 只响应导航栏点击「搜索」：回到落地页（影视/片商搜索跳转传 reset:false，不触发）
    if (reselectTab !== '/') return;
    lastReselectRef.current = tabReselect;
    startTransition(() => goLanding());
  }, [reselectTab, tabReselect, goLanding]);

  useEffect(() => {
    const onSearchEvent = () => {
      try {
        const key = sessionStorage.getItem('nextweb:home-search');
        if (!key) return;
        const region = sessionStorage.getItem('nextweb:home-prefix-region');
        const srcRaw = sessionStorage.getItem('nextweb:home-search-source');
        const saveRaw = sessionStorage.getItem('nextweb:home-search-save-src');
        const mkRaw = sessionStorage.getItem('nextweb:home-search-mk');
        sessionStorage.removeItem('nextweb:home-search');
        sessionStorage.removeItem('nextweb:home-mode');
        sessionStorage.removeItem('nextweb:home-prefix-region');
        sessionStorage.removeItem('nextweb:home-search-source');
        sessionStorage.removeItem('nextweb:home-search-save-src');
        sessionStorage.removeItem('nextweb:home-search-mk');
        const next = key.trim();
        if (next.length < SEARCH_KEYWORD_LENGTH_MIN) return;
        setDraft(next);
        setKeyword(next);
        setBrowsing(false);
        setMatchMode('exact');
        setSortType(DEFAULT_SORT_TYPE);
        setFilterTime('all');
        setFilterSize('all');
        setSearchRegion(region?.trim() || null);
        // 旧来源值：bitmagnet 归入「影视」，其余归入「片商」
        setSearchScope(srcRaw === 'sehua' ? 'maker' : 'movie');
        const nextSaveSource =
          saveRaw !== null
            ? parseSaveSourceParam(saveRaw)
            : srcRaw === 'sehua'
              ? 'maker'
              : 'search';
        const nextKindHint = parseMakerKindParam(mkRaw);
        setResultSaveSource(nextSaveSource);
        setResultKindHint(nextKindHint);
        syncSaveSourceUrl(nextSaveSource, nextKindHint);
        setSearchSource('all');
        setDetailHash(null);
        setScopeItem(null);
        setMode('results');
        setReloadToken((n) => n + 1);
      } catch {
        /* ignore */
      }
    };
    window.addEventListener('nextweb:home-search', onSearchEvent);
    return () => window.removeEventListener('nextweb:home-search', onSearchEvent);
  }, []);

  function submitSearch(raw?: string) {
    const next = (raw ?? draft).trim();
    if (!next) return;
    if (next.length < SEARCH_KEYWORD_LENGTH_MIN) {
      setMsg(`请输入至少 ${SEARCH_KEYWORD_LENGTH_MIN} 个字符`);
      return;
    }
    try {
      clearSaveSource();
    } catch {
      /* ignore */
    }
    setResultSaveSource('search');
    setResultKindHint(undefined);
    syncSaveSourceUrl('search');
    setDraft(next);
    setKeyword(next);
    setBrowsing(false);
    setSearchRegion(null);
    setMode('results');
    setReloadToken((n) => n + 1);
  }

  const isKeywordSearch = !browsing && keyword.length >= SEARCH_KEYWORD_LENGTH_MIN;

  /**
   * 搜索页进入详情的 115 转存目录：
   * - 关键词搜索按当前搜索范围：影视条目 → movie / tv（继承自影视详情），片商 → maker
   * - 最新浏览 / 深链详情按内容来源：色花堂（走搜索目录）→ search，磁力 → movie（无上下文时兜底电影）
   * 显式传入，避免 session 残留导致影视 / 片商窜台。
   */
  const detailSaveSource: P115SaveSource = isKeywordSearch
    ? resultSaveSource
    : detailSource === 'sehua'
      ? 'search'
      : 'movie';

  // 色花堂：仅「最新」浏览使用无限流；关键词搜索统一走范围聚合接口
  const sehuaActive = mode === 'results' && browsing;

  const sehuaQuery = useInfiniteQuery({
    queryKey: ['home', 'sehua', 'browse', reloadToken],
    queryFn: ({ pageParam, signal }) =>
      fetchBrowse({
        page: pageParam,
        pageSize: BROWSE_LATEST_PAGE_SIZE,
        signal,
      }),
    enabled: sehuaActive,
    initialPageParam: 1,
    getNextPageParam: (last, all, lastPageParam) => {
      if (!last.has_more) return undefined;
      const loaded = all.reduce((n, p) => n + p.resources.length, 0);
      if (loaded >= BROWSE_LATEST_MAX) return undefined;
      return lastPageParam + 1;
    },
  });

  const sehuaPages = sehuaQuery.data?.pages;
  const items = useMemo<ResourceItem[]>(() => {
    if (!sehuaPages?.length) return [];
    const seen = new Set<string>();
    const out: ResourceItem[] = [];
    for (const p of sehuaPages) {
      for (const r of p.resources) {
        if (seen.has(r.hash)) continue;
        seen.add(r.hash);
        out.push(r);
        if (out.length >= BROWSE_LATEST_MAX) break;
      }
      if (out.length >= BROWSE_LATEST_MAX) break;
    }
    return out;
  }, [sehuaPages]);

  const sehuaFirstTotal = sehuaPages?.[0]?.total_count ?? 0;
  const sehuaTotal = Math.min(sehuaFirstTotal || items.length, BROWSE_LATEST_MAX);
  const sehuaLoading = sehuaQuery.isLoading;
  const sehuaLoadingMore = sehuaQuery.isFetchingNextPage;
  const sehuaHasMore = sehuaQuery.hasNextPage;
  const sehuaError = sehuaQuery.isError
    ? sehuaQuery.error instanceof Error
      ? sehuaQuery.error.message
      : '加载失败'
    : '';

  useEffect(() => {
    if (!sehuaError) return;
    const softTimeout =
      /statement timeout|canceling statement|搜索超时|色花堂搜索超时/i.test(
        sehuaError,
      );
    // eslint-disable-next-line react-hooks/set-state-in-effect -- 错误文案映射，等价于旧版 fetch effect 内的 setMsg
    setMsg(
      softTimeout
        ? '色花堂搜索超时，可换关键词或稍后再试'
        : sehuaError === 'Not Found'
          ? '搜索接口未就绪，请重启 API 后再试'
          : sehuaError,
    );
  }, [sehuaError]);

  // 范围聚合搜索：影视（Bitmagnet + CloudSaver）/ 片商（AVDB + Bitmagnet + 色花堂）
  // 无限流仅由底部 sentinel 可见性触发，后端页码上限为 100
  const scopeQuery = useInfiniteQuery({
    queryKey: [
      'home',
      'scope',
      searchScope,
      searchSource,
      keyword,
      sortType,
      filterTime,
      filterSize,
      reloadToken,
    ],
    queryFn: ({ pageParam, signal }) =>
      fetchScopeSearch({
        scope: searchScope,
        source: searchSource,
        keyword,
        page: Math.min(100, Math.max(1, pageParam)),
        pageSize: SCOPE_PAGE_SIZE,
        sortType,
        filterTime,
        filterSize,
        signal,
      }),
    enabled: mode === 'results' && isKeywordSearch,
    initialPageParam: 1,
    getNextPageParam: (last, _all, lastPageParam) => {
      const nextPage = lastPageParam + 1;
      return last.hasMore && nextPage <= 100 ? nextPage : undefined;
    },
    placeholderData: (prev) => prev,
    staleTime: 60 * 1000,
    // 单页偶发失败自动重试，避免一次网络抖动打断
    retry: 2,
  });

  const staleScope = scopeQuery.isPlaceholderData;
  const scopePages = useMemo(
    () => (staleScope ? [] : (scopeQuery.data?.pages ?? [])),
    [staleScope, scopeQuery.data],
  );
  // 多批结果按 id 去重后顺序拼接：加载过程中只追加，不清空已展示内容
  const scopeItems = useMemo<ScopeSearchItem[]>(() => {
    const seen = new Set<string>();
    const out: ScopeSearchItem[] = [];
    for (const page of scopePages) {
      for (const item of page.items ?? []) {
        if (seen.has(item.id)) continue;
        seen.add(item.id);
        out.push(item);
      }
    }
    return out;
  }, [scopePages]);
  const scopeSourceErrors = useMemo(() => {
    const merged: Record<string, string> = {};
    for (const page of scopePages) Object.assign(merged, page.sourceErrors ?? {});
    return merged;
  }, [scopePages]);
  // placeholderData 会把上一次查询的结果挂在当前 key 下（isLoading 为 false），
  // 换关键词/重搜时必须按加载中处理，否则会显示旧结果且没有转圈。
  const scopeLoading =
    scopeQuery.isLoading ||
    (scopeQuery.isPlaceholderData && scopeQuery.isFetching && scopePages.length === 0);
  const scopeFetching = scopeQuery.isFetchingNextPage;
  const scopeHasMore = !staleScope && Boolean(scopeQuery.hasNextPage);
  const scopeError =
    scopeQuery.isError && scopePages.length === 0
      ? scopeQuery.error instanceof Error
        ? scopeQuery.error.message
        : '范围搜索失败'
      : '';
  // 已经有结果时后续批次失败：保留已加载内容，只提示可手动继续
  const scopeLoadMoreError =
    scopeQuery.isError && scopePages.length > 0
      ? scopeQuery.error instanceof Error
        ? scopeQuery.error.message
        : '加载更多失败'
      : '';

  const scopeIsFetching = scopeQuery.isFetching;
  const scopeIsError = scopeQuery.isError;
  const scopeHasNextPage = scopeQuery.hasNextPage;
  const fetchNextScopePage = scopeQuery.fetchNextPage;
  const lastScopePage = scopePages.length
    ? scopePages[scopePages.length - 1].page
    : 0;

  const scopeLoadMore = useCallback(() => {
    if (scopeIsError) {
      // 错误态重新搜索，避免对失败页码反复 fetchNextPage
      setReloadToken((n) => n + 1);
      return;
    }
    const nextPage = (lastScopePage || 0) + 1;
    if (scopeIsFetching || !scopeHasNextPage || nextPage > 100) return;
    void fetchNextScopePage();
  }, [
    scopeIsError,
    scopeIsFetching,
    scopeHasNextPage,
    lastScopePage,
    fetchNextScopePage,
  ]);

  const resultKeywords = keyword ? [keyword] : [];
  const activeLoading = browsing ? sehuaLoading : scopeLoading;
  const activeLoadingMore = browsing ? sehuaLoadingMore : scopeFetching;
  const activeHasMore = browsing ? sehuaHasMore : scopeHasMore;

  // 下拉刷新完成后收起指示器（首屏加载态结束即代表新数据已拉取）
  useEffect(() => {
    if (mode !== 'results') return;
    if (browsing ? !sehuaLoading : !scopeLoading) {
      finishPullToRefresh(scrollBodyRef);
    }
  }, [browsing, sehuaLoading, scopeLoading, mode, scrollBodyRef]);

  useEffect(() => {
    if (mode !== 'results' || detailHash || !browsing) return;
    if (!sehuaHasMore || sehuaLoading || sehuaLoadingMore) return;
    const el = sentinelRef.current;
    if (!el) return;
    const io = new IntersectionObserver(
      (entries) => {
        if (!entries.some((e) => e.isIntersecting)) return;
        if (sehuaQuery.hasNextPage) void sehuaQuery.fetchNextPage();
      },
      { root: scrollBodyRef.current, rootMargin: '240px 0px', threshold: 0 },
    );
    io.observe(el);
    return () => io.disconnect();
  }, [
    mode,
    detailHash,
    browsing,
    sehuaHasMore,
    sehuaLoading,
    sehuaLoadingMore,
    sehuaQuery,
    items.length,
    scrollBodyRef,
    sentinelRef,
  ]);

  // 范围搜索复用底部 sentinel：仅滚到底部附近且无错误/在途请求时拉下一页
  useEffect(() => {
    if (mode !== 'results' || !isKeywordSearch) return;
    if (detailHash || scopeItem || boardsOpen || pasteOpen) return;
    if (!scopeHasMore || scopeIsError || scopeIsFetching || lastScopePage >= 100) {
      return;
    }
    const el = sentinelRef.current;
    if (!el) return;
    const io = new IntersectionObserver(
      (entries) => {
        if (!entries.some((e) => e.isIntersecting)) return;
        if (lastScopePage + 1 > 100) return;
        scopeLoadMore();
      },
      { root: scrollBodyRef.current, rootMargin: '240px 0px', threshold: 0 },
    );
    io.observe(el);
    return () => io.disconnect();
  }, [
    mode,
    isKeywordSearch,
    detailHash,
    scopeItem,
    boardsOpen,
    pasteOpen,
    scopeHasMore,
    scopeIsError,
    scopeIsFetching,
    lastScopePage,
    scopeLoadMore,
    scopeItems.length,
    scrollBodyRef,
    sentinelRef,
  ]);

  const scopeLabel = searchScope === 'movie' ? '影视' : '片商';
  const hint = isKeywordSearch
    ? scopeLoading
      ? `${scopeLabel}搜索中…`
      : scopeError
        ? `${scopeLabel}搜索失败`
        : `${scopeLabel}，已加载 ${scopeItems.length} 条${
            scopeFetching
              ? '，继续加载中…'
              : scopeHasMore
                ? '，上拉加载更多'
                : ''
          }`
    : sehuaTotal > 0
      ? `最新 ${Math.min(sehuaTotal, BROWSE_LATEST_MAX)} 条`
      : '最新资源';

  function onFilterChange<T>(setter: (v: T) => void) {
    return (v: T) => {
      setter(v);
      scrollBodyRef.current?.scrollTo({ top: 0 });
    };
  }

  return {
    mode,
    draft,
    setDraft,
    keyword,
    browsing,
    sortType,
    setSortType,
    matchMode,
    setMatchMode,
    filterTime,
    setFilterTime,
    filterSize,
    setFilterSize,
    items,
    msg,
    setMsg,
    pasteOpen,
    setPasteOpen,
    boardsOpen,
    setBoardsOpen,
    openBoards,
    openP115Extract,
    detailHash,
    detailSource,
    detailSaveSource,
    resultSaveSource,
    resultKindHint,
    scopeItem,
    closeScopeDetail,
    searchRegion,
    searchScope,
    searchSource,
    onSearchSourceChange,
    mainCover,
    openSehualDetail,
    closeDetail,
    onSearchScopeChange,
    openScopeDetail,
    goLanding,
    submitSearch,
    isKeywordSearch,
    resultKeywords,
    scopeItems,
    scopeLoading,
    scopeFetching,
    scopeError,
    scopeSourceErrors,
    scopeHasMore,
    scopeLoadMore,
    scopeLoadMoreError,
    activeLoading,
    activeLoadingMore,
    activeHasMore,
    hint,
    onFilterChange,
    error: sehuaError,
    retrySearch,
  };
}
