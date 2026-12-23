'use client';

import { formatByteSize } from '@/lib/format';
import { parseEd2kLink } from '@/lib/resourceView';
import type { P115SaveSource, ScopeSearchItem } from '@/lib/api';
import type { ResourceItem } from '@/types/resource';
import { ResourceCard } from './ResourceCard';

/** 一键复制该条目的全部下载链接（磁力 / ed2k / 网盘链接，去重后按行拼接） */
export function scopeCopyTarget(item: ScopeSearchItem): string {
  const urls = scopeUrls(item)
    .map((u) => u.trim())
    .filter(Boolean);
  return [...new Set(urls)].join('\n');
}

type LinkRow = {
  kind: 'magnet' | 'ed2k' | 'link';
  primary: string;
  secondary: string;
  url: string;
  password?: string;
};

function shortHash(hash: string): string {
  const h = hash.trim().toUpperCase();
  if (h.length <= 16) return h;
  return `${h.slice(0, 8)}…${h.slice(-6)}`;
}

function decodeEd2kName(raw: string): string {
  try {
    return decodeURIComponent(raw.replace(/\+/g, ' '));
  } catch {
    return raw;
  }
}

export function scopeLinkRows(item: ScopeSearchItem): LinkRow[] {
  const rows: LinkRow[] = [];
  if (item.magnet) {
    rows.push({
      kind: 'magnet',
      primary: item.magnet,
      secondary: '',
      url: item.magnet,
    });
  }
  if (item.ed2k) {
    const parsed = parseEd2kLink(item.ed2k);
    rows.push({
      kind: 'ed2k',
      primary: parsed?.filename ? decodeEd2kName(parsed.filename) : item.ed2k,
      secondary: [
        parsed?.size ? formatByteSize(Number(parsed.size)) : '',
        parsed?.hash ? shortHash(parsed.hash) : '',
      ]
        .filter(Boolean)
        .join(' · '),
      url: item.ed2k,
    });
  }
  for (const link of item.links) {
    const url = link.url.trim();
    if (!url || rows.some((r) => r.url === url)) continue;
    rows.push({
      kind: 'link',
      primary: link.label || '链接',
      secondary: link.password ? `${url} · 提取码 ${link.password}` : url,
      url,
      password: link.password || undefined,
    });
  }
  return rows;
}

export function scopeSaveItem(item: ScopeSearchItem) {
  return {
    hash: item.hash ?? '',
    ed2k_link: item.ed2k ?? '',
    ed2k_links: [] as string[],
    extract_password: item.links.find((l) => l.password)?.password ?? null,
    description: '',
    name: item.title,
    title: item.title,
    link_kind: item.magnet ? 'magnet' : item.ed2k ? 'ed2k' : '115share',
    board_fid: item.boardFid ?? null,
  };
}

export function scopeUrls(item: ScopeSearchItem): string[] {
  return [item.magnet, item.ed2k, ...item.links.map((l) => l.url)].filter(
    (u): u is string => Boolean(u),
  );
}

export function scopeResourceItem(item: ScopeSearchItem): ResourceItem {
  const urls = scopeUrls(item);
  const primary = urls[0] || '';
  const names = (item.resourceNames || [])
    .map((x) => String(x || '').trim())
    .filter(Boolean);
  const resourceName = names[0] || item.title;
  const kind = item.magnet
    ? 'magnet'
    : item.ed2k
      ? 'ed2k'
      : primary.startsWith('magnet:')
        ? 'magnet'
        : primary.startsWith('ed2k://')
          ? 'ed2k'
          : item.category === 'pan'
            ? '115share'
            : 'other';
  return {
    hash: item.hash || item.id,
    name: resourceName,
    title: item.title,
    description: '',
    source_url: null,
    board_fid: item.boardFid ?? null,
    board_name: null,
    forum_id: null,
    forum_name: null,
    extract_password:
      item.links.find((l) => l.password)?.password ?? null,
    preview_images: item.thumbUrl ? [item.thumbUrl] : [],
    ed2k_links: urls,
    size: item.sizeBytes,
    ed2k_link: primary,
    link_kind: item.category === 'pan' ? '115share' : kind,
    single_file: urls.length <= 1,
    files_count: urls.length,
    files: [],
    created_at: 0,
    updated_at: 0,
    published_at: item.publishedAt,
    resource_names: names.length ? names : [resourceName],
    resource_count: Math.max(Number(item.resourceCount || 0), names.length, 1),
    resources: [],
  };
}

export function ScopeResultList({
  items,
  hasMore,
  loadingMore,
  loadError,
  saveSource,
  onLoadMore,
  onOpenDetail,
}: {
  items: ScopeSearchItem[];
  hasMore: boolean;
  loadingMore: boolean;
  /** 后续批次加载失败时的提示；已加载的结果保持展示 */
  loadError?: string;
  /** 当前搜索范围对应的转存目录：电影 → movie，电视剧 → tv，片商 → maker */
  saveSource: P115SaveSource;
  onLoadMore: () => void;
  onOpenDetail?: (item: ScopeSearchItem) => void;
}) {
  return (
    <>
      <div className="bm-result-list">
        {items.map((item) => (
          <ResourceCard
            key={item.id}
            item={scopeResourceItem(item)}
            saveSource={saveSource}
            badge={item.sourceLabel}
            badgeSource={item.source}
            onOpen={() => onOpenDetail?.(item)}
          />
        ))}
      </div>
      <div className="home-infinite">
        {loadingMore ? <p className="app-loading">加载更多…</p> : null}
        {loadError ? (
          <>
            <p className="app-footnote">{loadError}</p>
            <div className="app-actions" style={{ justifyContent: 'center' }}>
              <button
                type="button"
                className="app-btn-secondary"
                onClick={onLoadMore}
              >
                继续加载
              </button>
            </div>
          </>
        ) : null}
        {!hasMore && !loadError && !loadingMore ? (
          <p className="home-infinite__end">已全部加载</p>
        ) : null}
      </div>
    </>
  );
}
