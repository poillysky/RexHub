'use client';

import {
  startTransition,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { AppPush } from '@/components/ui/AppPush';
import { useTabNavigation, type TabRoute } from '@/shell';
import { useStackCover } from '@/hooks/useStackCover';
import { blurFocusedDescendant } from '@/lib/blurFocus';
import { makeHref, type HashRoute } from '@/shell/nav/urlNav';
import {
  usePageHistory,
  useTabLocation,
  useTabUrlSync,
} from '@/shell/nav/useTabHistory';
import { DramaCatalogBody } from './DramaCatalogBody';
import { DramaDetailBody } from './DramaDetailBody';
import { DramaHub } from './DramaHub';
import { DramaRankBody } from './DramaRankBody';
import { DramaSearchBody } from './DramaSearchBody';
import type { Stack } from './types';

const DRAMA_TAB: TabRoute = '/drama';
const DRAMA_ROOT_HREF = makeHref(DRAMA_TAB);

/** 当前页面 → 地址栏 */
function dramaHref(stack: Stack): string {
  switch (stack.kind) {
    case 'hub':
      return DRAMA_ROOT_HREF;
    case 'catalog':
      return makeHref(DRAMA_TAB, ['catalog'], {
        site: stack.site,
        name: stack.name,
      });
    case 'search':
      return makeHref(DRAMA_TAB, ['search'], {
        site: stack.site,
        name: stack.name,
        q: stack.q,
      });
    case 'rank':
      return makeHref(DRAMA_TAB, ['rank'], {
        site: stack.site,
        siteName: stack.siteName,
        group: stack.group,
        rank: stack.rank,
        title: stack.title,
      });
    case 'detail':
      return makeHref(DRAMA_TAB, ['detail'], {
        site: stack.site,
        siteName: stack.siteName,
        id: stack.card.id,
        title: stack.card.title,
        cover: stack.card.cover,
        desc: stack.card.description,
        season: stack.card.season,
        ec: stack.card.episodeCount,
      });
  }
}

/** 地址栏 → 当前页面（深链 / 刷新 / 前进后退） */
function parseDramaLocation(route: HashRoute): Stack | null {
  const q = route.query;
  const head = route.segments[0];

  switch (head) {
    case undefined:
      return { kind: 'hub' };
    case 'catalog': {
      const site = q.get('site');
      if (!site) return null;
      return { kind: 'catalog', site, name: q.get('name') || site };
    }
    case 'search': {
      const site = q.get('site');
      if (!site) return null;
      return {
        kind: 'search',
        site,
        name: q.get('name') || site,
        q: q.get('q') || '',
      };
    }
    case 'rank': {
      const site = q.get('site');
      const group = q.get('group');
      const rank = q.get('rank');
      if (!site || !group || !rank) return null;
      return {
        kind: 'rank',
        site,
        siteName: q.get('siteName') || site,
        group,
        rank,
        title: q.get('title') || rank,
      };
    }
    case 'detail': {
      const site = q.get('site');
      const id = q.get('id');
      if (!site || !id) return null;
      return {
        kind: 'detail',
        site,
        siteName: q.get('siteName') || site,
        card: {
          site,
          siteName: q.get('siteName') || site,
          id,
          title: q.get('title') || '',
          cover: q.get('cover') || '',
          description: q.get('desc') || '',
          season: Number(q.get('season')) || 0,
          episodeCount: Number(q.get('ec')) || 0,
        },
        back: { kind: 'hub' },
      };
    }
    default:
      return null;
  }
}

function DramaPageLayer({
  covered,
  children,
}: {
  covered: boolean;
  children: ReactNode;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (covered) blurFocusedDescendant(ref.current);
  }, [covered]);
  return (
    <div
      ref={ref}
      className={
        covered ? 'drama-page-layer app-stack-covered' : 'drama-page-layer'
      }
      aria-hidden={covered || undefined}
      {...(covered ? ({ inert: true } as Record<string, boolean>) : {})}
    >
      {children}
    </div>
  );
}

export function DramaScreen() {
  const tabCtx = useTabNavigation();
  const tabReselect = tabCtx?.tabReselect ?? 0;
  const reselectTab = tabCtx?.reselectTab ?? null;
  const lastReselectRef = useRef(tabReselect);
  const [stack, setStack] = useState<Stack>({ kind: 'hub' });
  const hubCover = useStackCover(
    stack.kind !== 'hub',
    'drama-hub',
    'app-hub drama-hub',
  );

  const nav = usePageHistory(DRAMA_TAB, DRAMA_ROOT_HREF, () => {
    setStack({ kind: 'hub' });
  });

  useTabLocation(DRAMA_TAB, (route) => {
    const next = parseDramaLocation(route);
    if (next) setStack(next);
  });
  useTabUrlSync(DRAMA_TAB, dramaHref(stack));

  const pushPage = (next: Stack) => {
    nav.push(dramaHref(next));
    startTransition(() => setStack(next));
  };

  // 再点当前 Tab：回到 Hub
  useEffect(() => {
    if (tabReselect === lastReselectRef.current) return;
    if (reselectTab !== '/drama') return;
    lastReselectRef.current = tabReselect;
    startTransition(() => setStack({ kind: 'hub' }));
  }, [reselectTab, tabReselect]);

  const hub = (
    <div {...hubCover}>
      <div className="media-hub__top">
        <div className="media-hub__top-row">
          <h1 className="app-hub__title">短剧</h1>
        </div>
      </div>
      <div className="app-hub__scroll">
        <DramaHub
          onOpen={(site) =>
            pushPage({
              kind: 'catalog',
              site: site.routeId || site.id,
              name: site.name,
            })
          }
        />
      </div>
    </div>
  );

  const renderPage = (page: Stack, covered: boolean): ReactNode => {
    if (page.kind === 'catalog') {
      return (
        <DramaPageLayer key={`drama-catalog-${page.site}`} covered={covered}>
          <AppPush
            title={page.name}
            scrollKey={`drama-catalog-${page.site}`}
            onBack={() => nav.back()}
          >
            <DramaCatalogBody
              site={page.site}
              onSearch={(q) =>
                pushPage({
                  kind: 'search',
                  site: page.site,
                  name: page.name,
                  q,
                })
              }
              onOpenRank={(groupId, rankId, rankTitle) =>
                pushPage({
                  kind: 'rank',
                  site: page.site,
                  siteName: page.name,
                  group: groupId,
                  rank: rankId,
                  title: rankTitle,
                })
              }
              onOpen={(card) =>
                pushPage({
                  kind: 'detail',
                  site: page.site,
                  siteName: page.name,
                  card,
                  back: page,
                })
              }
            />
          </AppPush>
        </DramaPageLayer>
      );
    }
    if (page.kind === 'search') {
      return (
        <DramaPageLayer key={`drama-search-${page.site}`} covered={covered}>
          <AppPush
            title="搜索"
            scrollKey={`drama-search-${page.site}-${page.q}`}
            onBack={() => nav.back()}
          >
            <DramaSearchBody
              site={page.site}
              initialQuery={page.q}
              onQueryChange={(q) => {
                if (q !== page.q) nav.replace(dramaHref({ ...page, q }));
              }}
              onOpen={(card) =>
                pushPage({
                  kind: 'detail',
                  site: page.site,
                  siteName: page.name,
                  card,
                  back: page,
                })
              }
            />
          </AppPush>
        </DramaPageLayer>
      );
    }
    if (page.kind === 'rank') {
      return (
        <DramaPageLayer
          key={`drama-rank-${page.site}-${page.group}-${page.rank}`}
          covered={covered}
        >
          <AppPush
            title={page.title}
            scrollKey={`drama-rank-${page.site}-${page.group}-${page.rank}`}
            onBack={() => nav.back()}
          >
            <DramaRankBody
              key={`${page.site}-${page.group}-${page.rank}`}
              site={page.site}
              group={page.group}
              rank={page.rank}
              onOpen={(card) =>
                pushPage({
                  kind: 'detail',
                  site: page.site,
                  siteName: page.siteName,
                  card,
                  back: page,
                })
              }
            />
          </AppPush>
        </DramaPageLayer>
      );
    }
    if (page.kind === 'detail') {
      return (
        <DramaPageLayer
          key={`drama-detail-${page.site}-${page.card.id}`}
          covered={covered}
        >
          <AppPush
            title={page.card.title || page.siteName}
            scrollKey={`drama-detail-${page.site}-${page.card.id}`}
            scrollMode="top"
            onBack={() => nav.back()}
          >
            <DramaDetailBody site={page.site} card={page.card} />
          </AppPush>
        </DramaPageLayer>
      );
    }
    return null;
  };

  const layers: ReactNode[] = [];
  if (stack.kind !== 'hub') {
    // 详情页返回时保留上一页 DOM 与状态，避免重新挂载触发淡入动画、图片重载和列表重拉
    if (stack.kind === 'detail' && stack.back.kind !== 'hub') {
      layers.push(renderPage(stack.back, true));
    }
    layers.push(renderPage(stack, false));
  }

  return (
    <div className="app-stack-root drama-stack">
      {hub}
      {layers}
    </div>
  );
}
