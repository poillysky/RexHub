/** 搜索首屏：转圈文案 + 资源行骨架 */
export function SearchResultsLoading({
  keyword,
  skeletonCount = 4,
}: {
  keyword?: string;
  skeletonCount?: number;
}) {
  const kw = String(keyword || '').trim();
  return (
    <div className="search-loading" aria-live="polite" aria-busy="true">
      <div className="search-loading__status">
        <span className="search-loading__spinner" aria-hidden />
        <span className="search-loading__text">
          正在搜索
          {kw ? (
            <>
              「
              <span className="search-loading__kw allow-select">{kw}</span>
              」
            </>
          ) : null}
          <span className="search-loading__dots" aria-hidden>
            <i />
            <i />
            <i />
          </span>
        </span>
      </div>
      <div className="search-skeleton" aria-hidden>
        {Array.from({ length: skeletonCount }, (_, i) => (
          <div key={i} className="bm-card search-skeleton__card">
            <div className="bm-card__head">
              <div className="search-skeleton__line search-skeleton__line--title" />
            </div>
            <div className="bm-card__body bm-card__body--links">
              <div className="search-skeleton__links">
                {Array.from({ length: i % 2 === 0 ? 2 : 3 }, (_, row) => (
                  <div className="search-skeleton__link-row" key={row}>
                    <span className="search-skeleton__idx" />
                    <span className="search-skeleton__link-text" />
                  </div>
                ))}
              </div>
            </div>
            <div className="bm-card__foot">
              <span className="search-skeleton__chip" />
              <span className="search-skeleton__pill search-skeleton__pill--end" />
              <span className="search-skeleton__pill" />
            </div>
          </div>
        ))}
      </div>
    </div>
  );
}
