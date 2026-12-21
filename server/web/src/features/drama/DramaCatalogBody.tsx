'use client';

import { ChevronRight, Search } from 'lucide-react';
import { LazyImg } from '@/components/SoftImg';
import type { DramaCard } from '@/lib/api';
import { SHELF_LIMIT, useDramaCatalog } from './useDramaScreen';

export function DramaCatalogBody({
  site,
  onSearch,
  onOpenRank,
  onOpen,
}: {
  site: string;
  onSearch: (q: string) => void;
  onOpenRank: (group: string, rank: string, title: string) => void;
  onOpen: (card: DramaCard) => void;
}) {
  const {
    keyword,
    setKeyword,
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
  } = useDramaCatalog(site, onSearch);

  const visibleSections = sections.filter(
    (section) => section.loading || section.error || section.items.length > 0,
  );
  const showShelf = !canFilter || mode === 'shelf';
  const showFilter = canFilter && mode === 'filter';

  return (
    <div className="drama-catalog">
      <form className="drama-search drama-search--page" onSubmit={submit} role="search">
        <Search size={16} className="drama-search__icon" aria-hidden />
        <input
          className="drama-search__input"
          value={keyword}
          onChange={(event) => setKeyword(event.target.value)}
          placeholder="搜索短剧"
          type="search"
          enterKeyHint="search"
          aria-label="搜索短剧"
        />
        <button
          type="submit"
          className="drama-search__submit"
          disabled={!keyword.trim()}
        >
          搜索
        </button>
      </form>

      {canFilter ? (
        <div className="drama-stage-bar">
          <div className="media-source-switch" role="tablist" aria-label="浏览方式">
            {(
              [
                ['shelf', '榜单'],
                ['filter', '筛选'],
              ] as const
            ).map(([key, label]) => (
              <button
                key={key}
                type="button"
                role="tab"
                aria-selected={mode === key}
                className={
                  mode === key
                    ? 'media-source-switch__btn is-active'
                    : 'media-source-switch__btn'
                }
                onClick={() => switchMode(key)}
              >
                {label}
              </button>
            ))}
          </div>
        </div>
      ) : null}

      {listsLoading ? (
        <div className="drama-shelves">
          {Array.from({ length: 3 }).map((_, i) => (
            <section key={i} className="media-shelf">
              <span className="drama-shelf-skel-title" />
              <div className="media-shelf__rail media-shelf__rail--skel" aria-hidden>
                {Array.from({ length: 5 }).map((__, j) => (
                  <span key={j} className="drama-card-skel drama-card-skel--rail" />
                ))}
              </div>
            </section>
          ))}
        </div>
      ) : null}

      {!listsLoading && listsError ? (
        <p className="drama-empty allow-select">{listsError}</p>
      ) : null}

      {!listsLoading && !listsError && showShelf ? (
        visibleSections.length > 0 ? (
          <div className="drama-shelves" id="drama-panel" role="tabpanel">
            {visibleSections.map((section) => (
              <section key={section.id} className="media-shelf">
                <button
                  type="button"
                  className="media-shelf__head"
                  onClick={() => {
                    if (canFilter) {
                      openRankAll({ id: section.id, title: section.title });
                    } else {
                      onOpenRank(section.group, section.id, section.title);
                    }
                  }}
                >
                  <span className="media-shelf__title">{section.title}</span>
                  <span className="media-shelf__more">
                    全部
                    <ChevronRight size={15} strokeWidth={2.25} aria-hidden />
                  </span>
                </button>
                {section.loading ? (
                  <div
                    className="media-shelf__rail media-shelf__rail--skel"
                    aria-hidden
                  >
                    {Array.from({ length: 5 }).map((_, i) => (
                      <span key={i} className="drama-card-skel drama-card-skel--rail" />
                    ))}
                  </div>
                ) : null}
                {!section.loading && section.error ? (
                  <p className="media-shelf__err allow-select">{section.error}</p>
                ) : null}
                {!section.loading && !section.error && section.items.length > 0 ? (
                  <div className="media-shelf__rail">
                    {section.items.slice(0, SHELF_LIMIT).map((card) => (
                      <button
                        key={card.id}
                        type="button"
                        className="drama-card drama-card--rail"
                        onClick={() => onOpen(card)}
                      >
                        <span className="drama-card__cover">
                          <LazyImg src={card.cover} alt="" loading="lazy" />
                          {card.episodeCount > 0 ? (
                            <span className="drama-card__badge">
                              {card.episodeCount}集
                            </span>
                          ) : null}
                        </span>
                        <span className="drama-card__title">{card.title}</span>
                      </button>
                    ))}
                  </div>
                ) : null}
              </section>
            ))}
          </div>
        ) : (
          <p className="drama-empty">这个源暂时没有榜单数据</p>
        )
      ) : null}

      {!listsLoading && !listsError && showFilter ? (
        <>
          {navRows.length > 0 || visibleFilters.length > 0 ? (
            <div className="drama-filter-panel" id="drama-filter-panel">
              {navRows.length > 0 ? (
                <div className="drama-filter-dim">
                  <span className="drama-filter-dim__name">类型</span>
                  <div className="drama-filter-row">
                    {navRows.map((row) => (
                      <button
                        key={row.id}
                        type="button"
                        aria-pressed={row.id === activeTid}
                        className={
                          row.id === activeTid
                            ? 'drama-filter-chip is-active'
                            : 'drama-filter-chip'
                        }
                        onClick={() => selectClass(row.id)}
                      >
                        {row.title}
                      </button>
                    ))}
                  </div>
                </div>
              ) : null}
              {visibleFilters.map(({ group, index }) => {
                const current = filterValues[String(index)] || '';
                return (
                  <div key={`${group.key}-${index}`} className="drama-filter-dim">
                    <span className="drama-filter-dim__name">{group.title}</span>
                    <div className="drama-filter-row">
                      <button
                        type="button"
                        aria-pressed={!current}
                        className={
                          current
                            ? 'drama-filter-chip'
                            : 'drama-filter-chip is-active'
                        }
                        onClick={() => setFilterValue(index, '')}
                      >
                        全部
                      </button>
                      {group.items.map((option) => {
                        const active = option.id === current;
                        return (
                          <button
                            key={option.id}
                            type="button"
                            aria-pressed={active}
                            className={
                              active
                                ? 'drama-filter-chip is-active'
                                : 'drama-filter-chip'
                            }
                            onClick={() => setFilterValue(index, active ? '' : option.id)}
                          >
                            {option.title}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                );
              })}
            </div>
          ) : null}

          {gridLoading ? (
            <div className="drama-grid">
              {Array.from({ length: 9 }).map((_, i) => (
                <span key={i} className="drama-card-skel" />
              ))}
            </div>
          ) : null}

          {!gridLoading && gridError && items.length === 0 ? (
            <p className="drama-empty allow-select">{gridError}</p>
          ) : null}

          {!gridLoading && !gridError && items.length === 0 ? (
            <p className="drama-empty">这个分类暂时没有内容</p>
          ) : null}

          {!gridLoading && items.length > 0 ? (
            <div className="drama-grid">
              {items.map((card) => (
                <button
                  key={card.id}
                  type="button"
                  className="drama-card"
                  onClick={() => onOpen(card)}
                >
                  <span className="drama-card__cover">
                    <LazyImg src={card.cover} alt="" loading="lazy" />
                    {card.episodeCount > 0 ? (
                      <span className="drama-card__badge">
                        {card.episodeCount}集
                      </span>
                    ) : null}
                  </span>
                  <span className="drama-card__title">{card.title}</span>
                </button>
              ))}
            </div>
          ) : null}

          {!gridLoading && items.length > 0 && gridError ? (
            <p className="drama-empty allow-select">{gridError}</p>
          ) : null}

          {!gridLoading && items.length > 0 && hasMore ? (
            <button
              type="button"
              className="drama-more"
              onClick={loadMore}
              disabled={gridLoadingMore}
            >
              {gridLoadingMore ? '加载中…' : '加载更多'}
            </button>
          ) : null}
        </>
      ) : null}
    </div>
  );
}
