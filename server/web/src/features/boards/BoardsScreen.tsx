'use client';

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useInfiniteQuery } from '@tanstack/react-query';
import { ChevronRight, Search, X } from 'lucide-react';
import {
  SEHUATANG_FORUM,
  type ShtForumBoard,
  type ShtForumCategory,
} from '@/config/sehuatangForum';
import { SEARCH_KEYWORD_LENGTH_MIN } from '@/config/search';
import { fetchBrowse } from '@/lib/api';
import type { ResourceItem } from '@/types/resource';
import { AppPush } from '@/components/ui/AppPush';
import { ResourceCard } from '@/features/home/ResourceCard';
import { ResourceDetailBody } from '@/features/home/ResourceDetailBody';
import { blurFocusedDescendant } from '@/lib/blurFocus';
import { navPush } from '@/shell/nav/urlNav';

type BoardView = {
  kind: 'board';
  category: ShtForumCategory;
  board: ShtForumBoard;
};

type ListView = {
  kind: 'list';
  title: string;
  boardFid: string;
  boardName: string;
};

type View = { kind: 'hub' } | BoardView | ListView;

const PAGE_SIZE = 15;

function BoardCard({
  name,
  mark,
  meta,
  tone = 0,
  onClick,
}: {
  name: string;
  /** 图标首字，默认取名称第一个字 */
  mark?: string;
  meta?: string;
  tone?: number;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      className="sht-board-card"
      data-tone={tone % 3}
      onClick={onClick}
    >
      <span className="sht-board-card__mark" aria-hidden>
        {(mark || name).slice(0, 1)}
      </span>
      <span className="sht-board-card__title">{name}</span>
      {meta ? <span className="sht-board-card__meta">{meta}</span> : null}
      <ChevronRight size={16} className="sht-board-card__chev" aria-hidden />
    </button>
  );
}

/**
 * 色花堂：Hub（两大分区 · 14 板）→ 子分类 → 最新资源列表
 * @param onClose 从仓库首页「板块」打开时传入，Hub 以 Push 展示并可返回
 */
export function BoardsScreen({ onClose }: { onClose?: () => void } = {}) {
  const embedded = typeof onClose === 'function';
  const [view, setView] = useState<View>({ kind: 'hub' });
  const [detailHash, setDetailHash] = useState<string | null>(null);

  const [boardDraft, setBoardDraft] = useState('');
  const [boardQuery, setBoardQuery] = useState('');
  const [listHint, setListHint] = useState('');
  const listKey =
    view.kind === 'list' ? `${view.boardFid || 'main'}|${view.boardName}` : '';
  const sentinelRef = useRef<HTMLDivElement | null>(null);
  const hubRef = useRef<HTMLDivElement | null>(null);
  const listCoverRef = useRef<HTMLDivElement | null>(null);
  // 内部层级栈：与浏览器历史一一对应，popstate 时逐层回退
  const stackRef = useRef<View[]>([]);
  const viewRef = useRef<View>(view);
  const detailRef = useRef<string | null>(detailHash);
  const onCloseRef = useRef(onClose);

  useEffect(() => {
    onCloseRef.current = onClose;
  }, [onClose]);

  useLayoutEffect(() => {
    if (view.kind === 'hub') return;
    blurFocusedDescendant(hubRef.current);
  }, [view.kind]);

  useLayoutEffect(() => {
    if (detailHash == null) return;
    blurFocusedDescendant(listCoverRef.current);
  }, [detailHash]);

  const clearSearch = useCallback(() => {
    setBoardDraft('');
    setBoardQuery('');
    setListHint('');
  }, []);

  const pushEntry = useCallback(() => {
    if (!embedded) return;
    try {
      // 走统一导航：写入 __navDepth，返回时可正确识别为「后退」
      navPush('#boards');
    } catch {
      /* ignore */
    }
  }, [embedded]);

  /** 进入下一层：压栈 + 压历史（嵌入首页时） */
  const go = useCallback(
    (next: View) => {
      stackRef.current.push(viewRef.current);
      viewRef.current = next;
      setView(next);
      pushEntry();
    },
    [pushEntry],
  );

  const openDetail = useCallback(
    (hash: string) => {
      detailRef.current = hash;
      setDetailHash(hash);
      pushEntry();
    },
    [pushEntry],
  );

  /** 本地回退一层；false 表示已到板块根，交由调用方关闭 */
  const backLocally = useCallback(() => {
    if (detailRef.current != null) {
      detailRef.current = null;
      setDetailHash(null);
      return true;
    }
    const prev = stackRef.current.pop();
    if (!prev) return false;
    viewRef.current = prev;
    setView(prev);
    clearSearch();
    return true;
  }, [clearSearch]);

  /** 页内返回：嵌入首页时走浏览器历史，保证与系统返回一致 */
  const onLayerBack = useCallback(() => {
    if (embedded) {
      try {
        window.history.back();
        return;
      } catch {
        /* ignore */
      }
    }
    if (!backLocally()) onCloseRef.current?.();
  }, [embedded, backLocally]);

  useEffect(() => {
    if (!embedded) return;
    const onPop = () => {
      if (!backLocally()) onCloseRef.current?.();
    };
    window.addEventListener('popstate', onPop);
    return () => window.removeEventListener('popstate', onPop);
  }, [embedded, backLocally]);

  const openBoard = useCallback(
    (category: ShtForumCategory, board: ShtForumBoard) => {
      clearSearch();
      if (board.types.length) {
        go({ kind: 'board', category, board });
        return;
      }
      go({
        kind: 'list',
        title: board.name,
        boardFid: board.fid,
        boardName: board.name,
      });
    },
    [clearSearch, go],
  );

  const openList = useCallback(
    (opts: { title: string; boardFid: string; boardName: string }) => {
      clearSearch();
      go({
        kind: 'list',
        title: opts.title,
        boardFid: opts.boardFid,
        boardName: opts.boardName,
      });
    },
    [clearSearch, go],
  );

  const submitBoardSearch = useCallback(() => {
    const q = boardDraft.trim();
    if (!q) {
      setListHint('');
      setBoardQuery('');
      return;
    }
    if (q.length < SEARCH_KEYWORD_LENGTH_MIN) {
      setListHint(`请输入至少 ${SEARCH_KEYWORD_LENGTH_MIN} 个字符`);
      return;
    }
    setListHint('');
    setBoardQuery(q);
  }, [boardDraft]);

  // 列表拉取（含板内搜索）：无限滚动交给 useInfiniteQuery
  const kw = view.kind === 'list' ? boardQuery.trim() : '';
  const listQuery = useInfiniteQuery({
    queryKey: ['boards', 'list', listKey, kw],
    queryFn: ({ signal, pageParam }) =>
      fetchBrowse({
        page: pageParam,
        pageSize: PAGE_SIZE,
        boardFid: view.kind === 'list' ? view.boardFid : '',
        board: view.kind === 'list' ? view.boardName : '',
        keyword: kw || undefined,
        signal,
      }),
    enabled: view.kind === 'list',
    initialPageParam: 1,
    // 同一板块短时间返回/再进入直接复用缓存，避免重复拉取慢查询
    staleTime: 60 * 1000,
    getNextPageParam: (last, _all, lastPageParam) =>
      last.has_more ? lastPageParam + 1 : undefined,
  });

  const items: ResourceItem[] = listQuery.data
    ? listQuery.data.pages.flatMap((p) => p.resources || [])
    : [];
  const loading = listQuery.isPending;
  const loadingMore = listQuery.isFetchingNextPage;
  const hasMore = listQuery.hasNextPage;
  const error = listQuery.isError
    ? listQuery.error instanceof Error
      ? listQuery.error.message
      : '加载失败'
    : '';

  const { hasNextPage, isFetchingNextPage, isError, fetchNextPage } = listQuery;
  const loadMore = useCallback(() => {
    // 出错后停止自动续拉，否则 sentinel 持续可见会无限重试
    if (isError || !hasNextPage || isFetchingNextPage) return;
    void fetchNextPage();
  }, [isError, hasNextPage, isFetchingNextPage, fetchNextPage]);

  useEffect(() => {
    if (view.kind !== 'list' || detailHash) return;
    const el = sentinelRef.current;
    if (!el) return;
    const io = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) void loadMore();
      },
      { root: el.closest('.app-push__body') || null, rootMargin: '120px' },
    );
    io.observe(el);
    return () => io.disconnect();
  }, [view, detailHash, loadMore, items.length]);

  const hubBody = (
    <div
      ref={embedded ? hubRef : undefined}
      className={embedded ? 'sht-hub sht-hub--push' : 'app-hub__scroll sht-hub'}
    >
      {!embedded ? <h1 className="app-hub__title">色花堂</h1> : null}

      {SEHUATANG_FORUM.map((cat, catIdx) => (
        <section key={cat.category} className="sht-section">
          <p className="sht-section__label">
            {cat.category}
            <span className="sht-section__count">{cat.boards.length}</span>
          </p>
          <div className="sht-board-grid">
            {cat.boards.map((b, i) => (
              <BoardCard
                key={b.fid}
                name={b.name}
                meta={b.types.length ? `${b.types.length} 子板` : '最新'}
                tone={catIdx * 3 + i}
                onClick={() => openBoard(cat, b)}
              />
            ))}
          </div>
        </section>
      ))}
    </div>
  );

  const pushes = (
    <>
      {view.kind === 'board' ? (
        <AppPush
          title={view.board.name}
          scrollKey={`boards-board-${view.board.fid}`}
          onBack={onLayerBack}
          skipEnterAnimation={embedded}
          restoreOnBackOnly
        >
          <div className="sht-section">
            <p className="sht-section__label">
              {view.board.name}
              <span className="sht-section__count">
                {view.board.types.length + 2}
              </span>
            </p>
            <div className="sht-board-grid sht-board-grid--push">
              <BoardCard
                name="全部最新"
                tone={0}
                onClick={() =>
                  openList({
                    title: view.board.name,
                    boardFid: view.board.fid,
                    boardName: view.board.name,
                  })
                }
              />
              {/* 主板块：只取板块自身分区，不含子板 type 帖子（按板块名精确匹配） */}
              <BoardCard
                name={`${view.board.name} · 主板块`}
                mark="主"
                tone={1}
                onClick={() =>
                  openList({
                    title: `${view.board.name} · 主板块`,
                    boardFid: '',
                    boardName: view.board.name,
                  })
                }
              />
              {view.board.types.map((t, i) => (
                <BoardCard
                  key={t.key}
                  name={t.type_name}
                  tone={i + 2}
                  onClick={() =>
                    openList({
                      title: t.name,
                      boardFid: t.key,
                      boardName: t.board_name,
                    })
                  }
                />
              ))}
            </div>
          </div>
        </AppPush>
      ) : null}

      {view.kind === 'list' ? (
        <AppPush
          title={view.title}
          scrollKey={`boards-list-${listKey}`}
          onBack={onLayerBack}
          skipEnterAnimation={embedded}
          restoreOnBackOnly
        >
          <div ref={listCoverRef} aria-hidden={detailHash != null || undefined}>
            <div className="sht-list-search">
              <div className="home-search__control home-search__control--compact">
                <label className="home-search__label">
                  <span className="sr-only">在本板搜索</span>
                  <input
                    className="home-search__input"
                    type="search"
                    enterKeyHint="search"
                    autoComplete="off"
                    autoCorrect="off"
                    spellCheck={false}
                    placeholder={`在「${view.title}」中搜索`}
                    value={boardDraft}
                    onChange={(e) => {
                      setBoardDraft(e.target.value);
                      if (listHint) setListHint('');
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        e.preventDefault();
                        (e.target as HTMLInputElement).blur();
                        submitBoardSearch();
                      }
                    }}
                  />
                </label>
                <div className="home-search__actions">
                  {boardDraft ? (
                    <button
                      type="button"
                      className="home-search__clear"
                      aria-label="清除"
                      onClick={() => {
                        setBoardDraft('');
                        setListHint('');
                        if (boardQuery) setBoardQuery('');
                      }}
                    >
                      <X size={16} strokeWidth={2.25} />
                    </button>
                  ) : null}
                  <button
                    type="button"
                    className="home-search__go"
                    aria-label="搜索"
                    onClick={() => submitBoardSearch()}
                  >
                    <Search size={16} strokeWidth={2.25} />
                  </button>
                </div>
              </div>
              {listHint ? (
                <p className="sht-list-search__hint">{listHint}</p>
              ) : null}
              {boardQuery ? (
                <p className="sht-list-search__hint sht-list-search__hint--ok">
                  筛选：{boardQuery}
                </p>
              ) : null}
            </div>

            {loading ? (
              <p className="app-loading">加载中…</p>
            ) : error ? (
              <div className="app-error">{error}</div>
            ) : items.length === 0 ? (
              <p className="app-empty">
                {boardQuery ? '本板无匹配结果' : '暂无资源'}
              </p>
            ) : (
              <section className="sht-section">
                <p className="sht-section__label">
                  {view.title || '最新'}
                  <span className="sht-section__count">
                    {items.length}
                    {hasMore ? '+' : ''}
                  </span>
                </p>
                <div className="bm-result-list">
                  {items.map((item, index) => (
                    <ResourceCard
                      key={`${item.hash}-${item.source_url || ''}-${index}`}
                      item={item}
                      keywords={boardQuery ? [boardQuery] : []}
                      onOpen={(hash) => openDetail(hash)}
                      saveSource="boards"
                    />
                  ))}
                  <div className="home-infinite">
                    <div
                      ref={sentinelRef}
                      className="home-infinite__sentinel"
                      aria-hidden
                    />
                    {loadingMore ? (
                      <p className="app-loading app-loading--more">加载更多…</p>
                    ) : null}
                    {!hasMore && items.length > 0 ? (
                      <p className="home-infinite__end">已全部加载</p>
                    ) : null}
                  </div>
                </div>
              </section>
            )}
          </div>
        </AppPush>
      ) : null}

      {detailHash ? (
        <AppPush
          title="详情"
          scrollKey={`boards-detail-${detailHash}`}
          scrollMode="top"
          onBack={onLayerBack}
          skipEnterAnimation={embedded}
        >
          <ResourceDetailBody hash={detailHash} source="boards" />
        </AppPush>
      ) : null}
    </>
  );

  // 嵌入仓库：直接输出 AppPush，勿再套 app-stack-root（会被挤出可视区）
  if (embedded) {
    return (
      <>
        <AppPush
          title="板块"
          scrollKey="home-boards-hub"
          onBack={onLayerBack}
          skipEnterAnimation
          restoreOnBackOnly
        >
          {hubBody}
        </AppPush>
        {pushes}
      </>
    );
  }

  return (
    <div className="app-stack-root">
      <div
        ref={hubRef}
        className="app-hub"
        aria-hidden={view.kind !== 'hub' || undefined}
      >
        {hubBody}
      </div>
      {pushes}
    </div>
  );
}
