'use client';

import { useEffect, useState, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Copy } from 'lucide-react';
import { fetchResource, proxiedCoverUrl, type P115SaveSource } from '@/lib/api';
import { SoftImg } from '@/components/SoftImg';
import { copyText } from '@/lib/clipboard';
import { formatByteSize, formatDate } from '@/lib/format';
import {
  copyAllLabel,
  getDetailTitle,
  getEd2kCopyText,
  getExtractPassword,
  linkSectionTitle,
  linksForResource,
  normalizeLinkKind,
  normalizeResourceView,
  shortSourceLabel,
} from '@/lib/detailResource';
import { AppMsg } from '@/components/ui/AppMsg';
import type { ResourceEntry, ResourceItem } from '@/types/resource';
import { P115SaveButton } from './P115SaveButton';

export function KvRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="bm-kv__row">
      <span className="bm-kv__k">{label}</span>
      <span className="bm-kv__v">{children}</span>
    </div>
  );
}

export function CopyableCode({
  value,
  onCopy,
}: {
  value: string;
  onCopy: (text: string) => void;
}) {
  return (
    <code
      className="bm-hash allow-select"
      title="点击复制"
      role="button"
      tabIndex={0}
      onClick={() => onCopy(value)}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          onCopy(value);
        }
      }}
    >
      {value}
    </code>
  );
}

type PreviewOrient = 'landscape' | 'portrait';

/** 无图 / 图片全部失败时的占位：按一张预览图的尺寸撑住高度，避免「图片」子卡片塌陷 */
export function PreviewPlaceholder({
  single = false,
  hint = '',
}: {
  single?: boolean;
  hint?: string;
}) {
  return (
    <div
      className={`detail-preview-grid${single ? ' detail-preview-grid--single' : ''}`}
      aria-hidden={!hint}
    >
      <span
        className={`detail-preview-grid__slot detail-preview-grid__slot--pending${
          single ? ' detail-preview-grid__slot--full' : ''
        }`}
      >
        {hint ? <span className="detail-preview-grid__empty">{hint}</span> : null}
      </span>
    </div>
  );
}

/** 详情预览：一行 4 槽，竖图 1 / 横图 2，同高；加载全部图 */
export function PreviewGrid({ images, bare = false }: { images: string[]; bare?: boolean }) {
  const MIN_PREVIEW_PX = 48;
  const [failed, setFailed] = useState<Record<number, true>>({});
  const [orientations, setOrientations] = useState<
    Record<number, PreviewOrient>
  >({});
  const proxied = images.map((u) => proxiedCoverUrl(u)).filter(Boolean);
  const proxiedKey = proxied.join('\0');

  const markFailed = (index: number) => {
    setFailed((prev) => (prev[index] ? prev : { ...prev, [index]: true }));
  };

  useEffect(() => {
    setFailed({});
    setOrientations({});
    if (!proxied.length) return;

    let cancelled = false;
    const loaders: HTMLImageElement[] = [];

    proxied.forEach((src, index) => {
      const img = new Image();
      loaders.push(img);
      const applyOk = () => {
        if (cancelled) return;
        if (
          !img.naturalWidth ||
          !img.naturalHeight ||
          img.naturalWidth < MIN_PREVIEW_PX ||
          img.naturalHeight < MIN_PREVIEW_PX
        ) {
          markFailed(index);
          return;
        }
        const next: PreviewOrient =
          img.naturalWidth > img.naturalHeight ? 'landscape' : 'portrait';
        setOrientations((prev) =>
          prev[index] === next ? prev : { ...prev, [index]: next },
        );
      };
      const applyErr = () => {
        if (cancelled) return;
        markFailed(index);
      };
      img.onload = applyOk;
      img.onerror = applyErr;
      img.src = src;
      if (img.complete && img.naturalWidth > 0) applyOk();
    });

    return () => {
      cancelled = true;
      for (const img of loaders) {
        img.onload = null;
        img.onerror = null;
        img.src = '';
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [proxiedKey]);

  const slots = proxied
    .map((src, index) => ({
      src,
      index,
      orient: orientations[index],
    }))
    .filter(
      (s): s is { src: string; index: number; orient: PreviewOrient } =>
        !failed[s.index] && Boolean(s.orient),
    );
  const stillLoading = proxied.some(
    (_, i) => !failed[i] && !orientations[i],
  );
  if (!proxied.length) return bare ? <PreviewPlaceholder /> : null;
  if (!slots.length && !stillLoading) {
    return bare ? <PreviewPlaceholder /> : null;
  }

  const grid = (
    <div className="detail-preview-grid">
      {slots.map(({ src, index, orient }) => (
        <span
          key={`${src}-${index}`}
          className={`detail-preview-grid__slot detail-preview-grid__slot--${orient}`}
        >
          <SoftImg
            src={src}
            className="detail-preview-grid__img"
            onError={() => markFailed(index)}
          />
        </span>
      ))}
      {stillLoading ? (
        <span className="detail-preview-grid__slot detail-preview-grid__slot--landscape detail-preview-grid__slot--pending" />
      ) : null}
    </div>
  );

  if (bare) return grid;

  return (
    <section className="bm-card">
      <header className="bm-card__head bm-card__head--static">内容预览</header>
      <div className="bm-card__body bm-card__body--preview">{grid}</div>
    </section>
  );
}

function ResourceBlock({
  res,
  index,
  view,
  source,
  kindHint,
  onCopy,
  onToast,
}: {
  res: ResourceEntry;
  index: number;
  view: ResourceItem;
  source?: P115SaveSource;
  kindHint?: string;
  onCopy: (text: string, success?: string) => void;
  onToast: (msg: string) => void;
}) {
  const [visible, setVisible] = useState(10);
  const links = res.links?.length
    ? res.links.map((l) => l.link).filter(Boolean)
    : res.link
      ? [res.link]
      : [];
  const shown = links.slice(0, visible);
  const allCopy = links.join('\n');
  const saveItem = {
    ...view,
    name: res.name,
    title: res.name || view.title,
    ed2k_link: links[0] || '',
    ed2k_links: links,
  };

  return (
    <article className="bm-card bm-resource-card">
      <header className="bm-card__head bm-card__head--static bm-resource-card__head">
        <span className="bm-resource-card__title">
          资源 {String(index + 1).padStart(2, '0')}
        </span>
        <span className="bm-card__chip bm-resource-card__count">
          链接 {links.length}
        </span>
      </header>
      <div className="bm-card__body bm-resource-card__body">
        <section className="bm-resource-subcard">
          <header className="bm-resource-subcard__head">信息</header>
          <div className="bm-resource-subcard__body">
            <div className="bm-kv">
              <KvRow label="资源名称">
                <span className="allow-select">{res.name}</span>
              </KvRow>
              {res.size_bytes ? (
                <KvRow label="资源大小">
                  <span className="allow-select">
                    {formatByteSize(res.size_bytes)}
                  </span>
                </KvRow>
              ) : null}
            </div>
          </div>
        </section>

        <section className="bm-resource-subcard">
          <header className="bm-resource-subcard__head bm-resource-subcard__head--actions">
            <span>链接</span>
            <div className="bm-card__actions">
              <P115SaveButton
                item={saveItem}
                urls={links}
                source={source}
                kindHint={kindHint}
                compact
                onToast={onToast}
              />
              {allCopy ? (
                <button
                  type="button"
                  className="bm-action-btn"
                  onClick={() => onCopy(allCopy, '已复制链接')}
                >
                  <Copy size={13} strokeWidth={2.25} aria-hidden />
                  复制全部 ({links.length})
                </button>
              ) : null}
            </div>
          </header>
          <div className="bm-resource-subcard__body">
            {links.length === 0 ? (
              <p className="detail-stub-hint">暂无链接</p>
            ) : (
              <>
                <ul className="bm-card__links">
                  {shown.map((link, linkIndex) => (
                    <li
                      className="bm-card__link-row"
                      key={`${link}-${linkIndex}`}
                    >
                      <span className="bm-card__link-idx" aria-hidden>
                        {String(linkIndex + 1).padStart(2, '0')}.
                      </span>
                      <div className="bm-card__link-main">
                        <span className="bm-card__link-code allow-select">
                          {link}
                        </span>
                        <button
                          type="button"
                          className="bm-card__link-copy"
                          aria-label={`复制链接 ${linkIndex + 1}`}
                          onClick={() => onCopy(link, '已复制')}
                        >
                          复制代码
                        </button>
                      </div>
                    </li>
                  ))}
                </ul>
                {links.length > visible ? (
                  <button
                    type="button"
                    className="bm-card__links-more"
                    onClick={() => setVisible((n) => n + 10)}
                  >
                    显示更多链接（剩余 {links.length - visible} 条）
                  </button>
                ) : null}
              </>
            )}
          </div>
        </section>

        <section className="bm-resource-subcard">
          <header className="bm-resource-subcard__head">图片</header>
          <div className="bm-resource-subcard__body">
            {res.images.length > 0 ? (
              <PreviewGrid images={res.images} bare />
            ) : (
              <PreviewPlaceholder hint="暂无图片" />
            )}
          </div>
        </section>
      </div>
    </article>
  );
}

/** 色花详情：对齐 Bitmagnet bm-detail 分区 + 共用文件图标 */
export function ResourceDetailBody({
  hash,
  source,
  kindHint,
}: {
  hash: string;
  /** 转存目录：影视 → media，片商 → maker，搜索/AI → search */
  source?: P115SaveSource;
  kindHint?: string;
}) {
  const [msg, setMsg] = useState('');
  const [visibleLinks, setVisibleLinks] = useState(50);
  const [visibleResources, setVisibleResources] = useState(10);
  useEffect(() => {
    setVisibleLinks(50);
    setVisibleResources(10);
  }, [hash]);
  const query = useQuery({
    queryKey: ['resource', 'detail', hash],
    queryFn: ({ signal }) => fetchResource(hash, signal),
    staleTime: 60 * 1000,
    retry: 1,
  });
  const loading = query.isPending;
  const error = query.isError
    ? query.error instanceof Error
      ? query.error.message
      : '加载失败'
    : '';
  const item = query.data ?? null;

  async function onCopy(text: string, success = '已复制') {
    if (!text?.trim()) {
      setMsg('暂无链接可复制');
      return;
    }
    const ok = await copyText(text);
    setMsg(ok ? success : '复制失败');
  }

  if (loading) return <p className="app-loading">加载中…</p>;
  if (error) return <div className="app-error">{error}</div>;
  if (!item) return null;

  const view = normalizeResourceView(item);
  const displayTitle = getDetailTitle(view) || hash;
  const extractPassword = getExtractPassword(view);
  const previews = view.preview_images || [];
  const links = linksForResource(view);
  const allCopy = getEd2kCopyText(view);
  const shownLinks = links.slice(0, visibleLinks);
  const kind = normalizeLinkKind(view.link_kind);
  const passwordLabel = kind === '115share' ? '分享码' : '解压密码';
  const resourceBlocks = (view.resources || []).map((res, index) => {
    const name = (res.name || res.filename || '').trim() || `资源 ${index + 1}`;
    const images = Array.isArray(res.images)
      ? res.images.filter(Boolean)
      : [];
    return { ...res, name, images };
  });
  const shownResourceBlocks = resourceBlocks.slice(0, visibleResources);
  const hasResourceImages = resourceBlocks.some((r) => r.images.length > 0);

  return (
    <div className="bm-detail">
      {msg ? <AppMsg onDismiss={() => setMsg('')}>{msg}</AppMsg> : null}

      <h1 className="bm-detail__title allow-select">{displayTitle}</h1>

      <div className="bm-detail__stack">
        <section className="bm-card">
          <header className="bm-card__head bm-card__head--static">帖子信息</header>
          <div className="bm-card__body">
            <div className="bm-kv">
              {view.board_name ? (
                <KvRow label="板块">
                  <span className="allow-select">{view.board_name}</span>
                </KvRow>
              ) : null}
              {view.source_url ? (
                <KvRow label="来源">
                  <a
                    className="bm-magnet-line allow-select"
                    href={view.source_url}
                    target="_blank"
                    rel="noreferrer"
                  >
                    {shortSourceLabel(view.source_url)}
                  </a>
                </KvRow>
              ) : null}
              {view.created_at ? (
                <KvRow label="收录">
                  <span className="allow-select">
                    {formatDate(view.created_at)}
                  </span>
                </KvRow>
              ) : null}
              {view.published_at ? (
                <KvRow label="发布时间">
                  <span className="allow-select">{view.published_at}</span>
                </KvRow>
              ) : null}
              {extractPassword ? (
                <KvRow label={passwordLabel}>
                  <CopyableCode
                    value={extractPassword}
                    onCopy={(v) => void onCopy(v, '已复制密码')}
                  />
                </KvRow>
              ) : null}
              {!extractPassword &&
              !view.board_name &&
              !view.source_url &&
              !view.created_at &&
              !view.published_at ? (
                <KvRow label="Hash">
                  <span className="allow-select">{view.hash}</span>
                </KvRow>
              ) : null}
            </div>
          </div>
        </section>

        {resourceBlocks.length > 0 ? (
          <>
            <div className="bm-resources">
              {shownResourceBlocks.map((res, index) => (
                <ResourceBlock
                  key={`${res.name}-${index}`}
                  res={res}
                  index={index}
                  view={view}
                  source={source}
                  kindHint={kindHint}
                  onCopy={(v, s) => void onCopy(v, s)}
                  onToast={setMsg}
                />
              ))}
            </div>
            {resourceBlocks.length > visibleResources ? (
              <button
                type="button"
                className="bm-card__links-more"
                onClick={() => setVisibleResources((n) => n + 10)}
              >
                显示更多（剩余 {resourceBlocks.length - visibleResources} 个资源）
              </button>
            ) : null}
          </>
        ) : (
          <section className="bm-card">
            <header className="bm-card__head bm-card__head--static bm-card__head--actions">
              <span>{linkSectionTitle(view.link_kind)}</span>
              <div className="bm-card__actions">
                <P115SaveButton
                  item={view}
                  source={source}
                  kindHint={kindHint}
                  compact
                  onToast={setMsg}
                />
                {allCopy ? (
                  <button
                    type="button"
                    className="bm-action-btn"
                    onClick={() =>
                      void onCopy(
                        allCopy,
                        kind === 'magnet' ? '已复制磁力' : '已复制链接',
                      )
                    }
                  >
                    <Copy size={13} strokeWidth={2.25} aria-hidden />
                    {copyAllLabel(view)}
                  </button>
                ) : null}
              </div>
            </header>
            <div className="bm-card__body">
              {links.length === 0 ? (
                <p className="detail-stub-hint">
                  {kind === 'stub' ? '暂无可用下载链接' : '暂无链接'}
                </p>
              ) : (
                <>
                  <ul className="bm-card__links">
                    {shownLinks.map((link, index) => (
                      <li key={`${link}-${index}`} className="bm-card__link-row">
                        <span className="bm-card__link-idx" aria-hidden>
                          {String(index + 1).padStart(2, '0')}.
                        </span>
                        <div className="bm-card__link-main">
                          <span className="bm-card__link-code allow-select">
                            {link}
                          </span>
                          <button
                            type="button"
                            className="bm-card__link-copy"
                            aria-label={`复制链接 ${index + 1}`}
                            onClick={() => void onCopy(link, '已复制')}
                          >
                            复制代码
                          </button>
                        </div>
                      </li>
                    ))}
                  </ul>
                  {links.length > visibleLinks ? (
                    <button
                      type="button"
                      className="bm-card__links-more"
                      onClick={() => setVisibleLinks((n) => n + 50)}
                    >
                      显示更多（剩余 {links.length - visibleLinks} 条）
                    </button>
                  ) : null}
                </>
              )}
            </div>
          </section>
        )}

        {!hasResourceImages && previews.length > 0 ? (
          <PreviewGrid images={previews} />
        ) : null}
      </div>
    </div>
  );
}
