'use client';

import { formatByteSize } from '@/lib/format';
import { linkKindOf, parseEd2kLink } from '@/lib/resourceView';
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
  const links = item.links || [];
  const rows: LinkRow[] = [];
  for (const url of scopeUrls(item)) {
    const link = links.find((l) => l.url.trim() === url);
    const kind = linkKindOf(url);
    if (kind === 'magnet') {
      rows.push({
        kind: 'magnet',
        primary: link?.label || url,
        secondary: '',
        url,
        password: link?.password || undefined,
      });
    } else if (kind === 'ed2k') {
      const parsed = parseEd2kLink(url);
      rows.push({
        kind: 'ed2k',
        primary: parsed?.filename
          ? decodeEd2kName(parsed.filename)
          : link?.label || url,
        secondary: [
          parsed?.size ? formatByteSize(Number(parsed.size)) : '',
          parsed?.hash ? shortHash(parsed.hash) : '',
        ]
          .filter(Boolean)
          .join(' '),
        url,
        password: link?.password || undefined,
      });
    } else {
      rows.push({
        kind: 'link',
        primary: link?.label || '链接',
        secondary: link?.password ? `${url} 提取码 ${link.password}` : url,
        url,
        password: link?.password || undefined,
      });
    }
  }
  return rows;
}

export function scopeLinkKind(
  item: ScopeSearchItem,
): 'magnet' | 'ed2k' | '115share' | 'other' {
  const kind = linkKindOf(scopeUrls(item)[0]);
  if (kind === 'magnet' || kind === 'ed2k' || kind === '115share') return kind;
  return 'other';
}

export function scopeSaveItem(item: ScopeSearchItem) {
  const urls = scopeUrls(item);
  return {
    hash: item.hash ?? '',
    ed2k_link: urls[0] || '',
    ed2k_links: urls,
    extract_password: (item.links || []).find((l) => l.password)?.password ?? null,
    description: '',
    name: item.title,
    title: item.title,
    link_kind: scopeLinkKind(item),
    board_fid: item.boardFid ?? null,
  };
}

export function scopeUrls(item: ScopeSearchItem): string[] {
  const candidates = [
    ...(item.links || []).map((l) => l?.url),
    item.magnet,
    item.ed2k,
  ];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of candidates) {
    const u = String(raw || '').trim();
    if (!u || u.toLowerCase().startsWith('unavailable://') || seen.has(u)) continue;
    seen.add(u);
    out.push(u);
  }
  return out;
}

export function scopeResourceItem(item: ScopeSearchItem): ResourceItem {
  const urls = scopeUrls(item);
  const primary = urls[0] || '';
  const names = (item.resourceNames || [])
    .map((x) => String(x || '').trim())
    .filter(Boolean);
  const resourceName = names[0] || item.title;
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
      (item.links || []).find((l) => l.password)?.password ?? null,
    preview_images: item.thumbUrl ? [item.thumbUrl] : [],
    ed2k_links: urls,
    size: item.sizeBytes,
    ed2k_link: primary,
    link_kind: scopeLinkKind(item),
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
  kindHint,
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
  kindHint?: string;
  onLoadMore: () => void;
  onOpenDetail?: (item: ScopeSearchItem) => void;
}) {
  return (
    <>
      <div className="bm-result-list">
        {items.map((item, index) => (
          <ResourceCard
            key={`${item.id}-${item.hash || item.source}-${index}`}
            item={scopeResourceItem(item)}
            downloadUrls={scopeUrls(item)}
            saveSource={saveSource}
            kindHint={kindHint}
            badge={item.sourceLabel}
            badgeSource={item.source}
            onOpen={() => onOpenDetail?.(item)}
          />
        ))}
      </div>
      <div className="home-infinite">
        {loadingMore ? <p className="app-loading app-loading--more">加载更多…</p> : null}
        {loadError ? (
          <>
            <p className="app-footnote">{loadError}</p>
            <div className="app-actions" style={{ justifyContent: 'center' }}>
              <button
                type="button"
                className="app-btn-secondary"
                onClick={onLoadMore}
              >
                重新加载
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
