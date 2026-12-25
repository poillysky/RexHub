'use client';

import { ChevronRight, Clapperboard } from 'lucide-react';
import { SoftImg } from '@/components/SoftImg';
import type { DramaSite } from '@/lib/api';
import { useState, type CSSProperties } from 'react';
import { useDramaSites } from './useDramaScreen';
import { sanitizeSvgIcon } from './sanitizeSvg';

type TierId = 'serious' | 'private';

function SiteCard({
  site,
  index,
  onOpen,
}: {
  site: DramaSite;
  index: number;
  onOpen: (site: DramaSite) => void;
}) {
  const ui = site.ui?.shortdrama;
  const accent = ui?.accent;
  const logoSrc = ui?.logo || '';
  const [failedLogo, setFailedLogo] = useState('');
  const showLogo = Boolean(logoSrc) && failedLogo !== logoSrc;
  const cardStyle = accent
    ? ({ '--site-accent': accent } as CSSProperties)
    : undefined;
  return (
    <button
      type="button"
      className="drama-site-card"
      style={cardStyle}
      onClick={() => onOpen(site)}
    >
      <span
        className={`drama-site-card__logo${
          showLogo ? ' is-logo-image' : index === 0 ? ' is-hot' : ''
        }`}
        style={
          accent && !showLogo
            ? {
                background: `linear-gradient(135deg, ${accent}, color-mix(in srgb, ${accent} 55%, #fff))`,
                boxShadow: `0 6px 16px color-mix(in srgb, ${accent} 30%, transparent)`,
              }
            : undefined
        }
        aria-hidden
      >
        {showLogo ? (
          <SoftImg
            className="drama-site-card__logo-img"
            src={logoSrc}
            loading="lazy"
            onError={() => setFailedLogo(logoSrc)}
          />
        ) : ui?.icon ? (
          <span
            className="drama-site-card__glyph"
            dangerouslySetInnerHTML={{ __html: sanitizeSvgIcon(ui.icon) }}
          />
        ) : (
          <Clapperboard size={22} strokeWidth={1.9} aria-hidden />
        )}
      </span>
      <span className="drama-site-card__main">
        <span className="drama-site-card__name">
          {ui?.title || site.name}
          {ui?.badge ? (
            <span className="drama-site-card__badge">{ui.badge}</span>
          ) : null}
        </span>
        {ui?.subtitle ? (
          <span className="drama-site-card__desc">
            {ui.subtitle.replace(/\s*·\s*/g, ' ')}
          </span>
        ) : null}
      </span>
      <ChevronRight
        size={18}
        className="drama-site-card__arrow"
        aria-hidden
      />
    </button>
  );
}

export function DramaHub({ onOpen }: { onOpen: (site: DramaSite) => void }) {
  const { sites, loading, error } = useDramaSites();
  const [tier, setTier] = useState<TierId>('serious');

  const tabs = [
    {
      id: 'serious' as TierId,
      title: '常规',
      items: sites.filter((site) => (site.tier ?? 'serious') !== 'private'),
    },
    {
      id: 'private' as TierId,
      title: '私密',
      items: sites.filter((site) => site.tier === 'private'),
    },
  ];
  // 常规区没有片源而私密区有时，直接落到私密页，避免首屏空白
  const effectiveTier: TierId =
    tier === 'serious' && tabs[0].items.length === 0 && tabs[1].items.length > 0
      ? 'private'
      : tier;
  const activeIndex = Math.max(
    0,
    tabs.findIndex((tab) => tab.id === effectiveTier),
  );

  return (
    <section className="drama-hub__section">
      {loading && sites.length === 0 ? (
        <div className="drama-sites">
          {Array.from({ length: 4 }).map((_, i) => (
            <span key={i} className="drama-site-skel" />
          ))}
        </div>
      ) : null}
      {!loading && error && sites.length === 0 ? (
        <p className="drama-empty allow-select">{error}</p>
      ) : null}
      {!loading && !error && sites.length === 0 ? (
        <p className="drama-empty">暂无可用的短剧片源</p>
      ) : null}
      {sites.length > 0 ? (
        <>
          <div className="drama-tier-tabs" role="tablist" aria-label="短剧分区">
            <span
              className="drama-tier-tabs__thumb"
              style={{ transform: `translateX(${activeIndex * 100}%)` }}
              aria-hidden
            />
            {tabs.map((tab) => (
              <button
                key={tab.id}
                type="button"
                role="tab"
                aria-selected={tab.id === effectiveTier}
                className={
                  tab.id === effectiveTier
                    ? 'drama-tier-tabs__btn is-active'
                    : 'drama-tier-tabs__btn'
                }
                onClick={() => setTier(tab.id)}
              >
                {tab.title}
                <span className="drama-tier-tabs__count">{tab.items.length}</span>
              </button>
            ))}
          </div>
          {tabs.map((tab) => {
            const isActive = tab.id === effectiveTier;
            return (
              <div
                key={tab.id}
                className={
                  isActive ? 'drama-tier-page is-active' : 'drama-tier-page'
                }
                role="tabpanel"
                aria-label={tab.title}
                hidden={!isActive}
              >
                {tab.items.length > 0 ? (
                  <div className="drama-sites">
                    {tab.items.map((site, index) => (
                      <SiteCard
                        key={site.routeId || site.id}
                        site={site}
                        index={index}
                        onOpen={onOpen}
                      />
                    ))}
                  </div>
                ) : (
                  <p className="drama-empty">
                    {tab.id === 'private' ? '暂无私密片源' : '暂无常规片源'}
                  </p>
                )}
              </div>
            );
          })}
        </>
      ) : null}
    </section>
  );
}
