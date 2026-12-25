
import { memo, useMemo, useState, type MouseEvent } from 'react';
import type { ResourceItem } from '@/types/resource';
import type { P115SaveSource } from '@/lib/api';
import { parseHighlight } from '@/lib/format';
import { normalizeResourceView, parseEd2kLink } from '@/lib/resourceView';
import { copyText } from '@/lib/clipboard';
import { AppMsg } from '@/components/ui/AppMsg';
import { ContextMenu } from '@/components/ui/ContextMenu';
import { useLongPress } from '@/hooks/useLongPress';
import { useHaptics } from '@/shell';
import {
  getEd2kCopyText,
  linksForResource,
  normalizeLinkKind,
} from '@/lib/detailResource';
import { SEARCH_DISPLAY_FILES_MAX } from '@/config/search';
import { P115SaveButton } from './P115SaveButton';

function CardResourcesBody({
  names,
  total,
  kind,
  onOpen,
}: {
  names: string[];
  total: number;
  kind: ReturnType<typeof normalizeLinkKind>;
  onOpen: () => void;
}) {
  const shown = names.slice(0, SEARCH_DISPLAY_FILES_MAX);
  const count = Math.max(total, names.length);
  const hidden = Math.max(0, count - shown.length);

  if (!shown.length) {
    return (
      <div className="bm-card__body">
        <p className="bm-card__links-empty">
          {kind === 'stub' ? '暂无可用下载链接' : '暂无资源'}
        </p>
      </div>
    );
  }

  return (
    <div className="bm-card__body bm-card__body--links">
      <ul className="bm-card__links">
        {shown.map((name, index) => (
          <li key={`${name}-${index}`} className="bm-card__link-row">
            <span className="bm-card__link-idx" aria-hidden>
              {String(index + 1).padStart(2, '0')}.
            </span>
            <div className="bm-card__link-main">
              <button
                type="button"
                className="bm-card__res-name allow-select"
                onClick={onOpen}
                title={name}
              >
                {name}
              </button>
            </div>
          </li>
        ))}
      </ul>
      {hidden > 0 ? (
        <button
          type="button"
          className="bm-card__links-more"
          onClick={onOpen}
        >
          另有 {hidden} 个资源，进详情查看
        </button>
      ) : null}
    </div>
  );
}

/** 色花卡片：帖子标题 / 部分资源名称 / 底栏 */
function ResourceCardInner({
  item,
  keywords = [],
  onOpen,
  badge,
  badgeSource,
  saveSource,
  kindHint,
  downloadUrls,
}: {
  item: ResourceItem;
  keywords?: string[];
  onOpen: (hash: string) => void;
  badge?: string;
  badgeSource?: string;
  /** 115 转存目录来源，按入口显式传入 */
  saveSource: P115SaveSource;
  kindHint?: string;
  /** 聚合条目完整下载链接（含 HTTP 离线链接） */
  downloadUrls?: string[];
  /** 保留兼容；列表不再展示预览图 */
  cropRegion?: string;
}) {
  const [msg, setMsg] = useState('');
  const [menuOpen, setMenuOpen] = useState(false);
  const haptics = useHaptics();
  const { view, title, kind, links, copyTextAll, resourceNames, resourceCount } =
    useMemo(() => {
      const v = normalizeResourceView(item);
      const k = normalizeLinkKind(v.link_kind);
      const linkList = downloadUrls?.length ? downloadUrls : linksForResource(v);
      const names = (
        v.resource_names?.length
          ? v.resource_names
          : (v.resources || []).map((r) => r.name)
      ).filter((x) => String(x || '').trim());
      let fallbackNames = names.length
        ? names
        : (v.files || []).map((f) => f.path).filter(Boolean);
      if (!fallbackNames.length) {
        fallbackNames = linkList
          .map((link) => {
            const ed2k = parseEd2kLink(link);
            if (ed2k?.filename) return ed2k.filename;
            const m = link.match(/[?&]dn=([^&]+)/i);
            if (!m) return '';
            try {
              return decodeURIComponent(m[1].replace(/\+/g, ' '));
            } catch {
              return m[1];
            }
          })
          .filter(Boolean);
      }
      const total =
        Number(v.resource_count || 0) ||
        Math.max(fallbackNames.length, linkList.length);
      return {
        view: v,
        title: v.title || v.name || v.hash,
        kind: k,
        links: linkList,
        copyTextAll: downloadUrls?.length ? linkList.join('\n') : getEd2kCopyText(v),
        resourceNames: fallbackNames,
        resourceCount: total,
      };
    }, [item, downloadUrls]);

  const cardRef = useLongPress<HTMLElement>(() => {
    haptics.trigger('nudge');
    setMenuOpen(true);
  }, {
    onHaptic: () => haptics.trigger('nudge'),
  });

  async function onCopyLink(e: MouseEvent) {
    e.preventDefault();
    e.stopPropagation();
    if (!copyTextAll?.trim()) {
      setMsg(kind === 'stub' ? '暂无可用链接' : '无链接可复制');
      return;
    }
    const ok = await copyText(copyTextAll);
    setMsg(
      ok
        ? kind === 'magnet'
          ? '已复制磁力'
          : kind === '115share'
            ? '已复制分享'
            : '已复制链接'
        : '复制失败',
    );
  }

  async function copyFromMenu() {
    if (!copyTextAll?.trim()) {
      setMsg(kind === 'stub' ? '暂无可用链接' : '无链接可复制');
      return;
    }
    const ok = await copyText(copyTextAll);
    setMsg(ok ? '已复制链接' : '复制失败');
  }

  return (
    <article className="bm-card" ref={cardRef}>
      <ContextMenu
        open={menuOpen}
        title={title}
        onClose={() => setMenuOpen(false)}
        actions={[
          {
            label: '打开详情',
            onSelect: () => onOpen(view.hash),
          },
          {
            label: copyTextAll?.trim() ? '复制链接' : '无链接可复制',
            onSelect: () => void copyFromMenu(),
          },
        ]}
      />
      <header className="bm-card__head">
        <button
          type="button"
          className="bm-card__title allow-select"
          title={title}
          onClick={() => onOpen(view.hash)}
        >
          <span
            className={`bm-card__title-text${
              badge ? ' bm-card__title-text--inline-badge' : ''
            }`}
          >
            {badge ? (
              <span
                className={`bm-card__badge bm-card__badge--inline${
                  badgeSource ? ` bm-card__badge--${badgeSource}` : ''
                }`}
              >
                {badge}
              </span>
            ) : null}
            <span
              dangerouslySetInnerHTML={{
                __html: parseHighlight(title, keywords),
              }}
            />
          </span>
        </button>
      </header>
      <CardResourcesBody
        names={resourceNames}
        total={resourceCount}
        kind={kind}
        onOpen={() => onOpen(view.hash)}
      />
      <footer className="bm-card__foot">
        {copyTextAll ? (
          <span className="bm-card__magnet-ico" aria-hidden="true">
            {kind === 'magnet' ? '🧲' : '🔗'}
          </span>
        ) : null}
        <div className="bm-card__meta bm-card__meta--lead">
          <span className="bm-card__chip">
            {resourceCount > 1 ? '多资源' : '单资源'}
          </span>
          {view.published_at ? (
            <span className="bm-card__chip">发布 {view.published_at}</span>
          ) : null}
          {kind === '115share' ? (
            <span className="bm-card__chip">网盘</span>
          ) : null}
        </div>
        {copyTextAll ? (
          <button
            type="button"
            className="bm-card__magnet"
            onClick={(e) => void onCopyLink(e)}
          >
            复制链接
          </button>
        ) : null}
        <P115SaveButton
          item={view}
          urls={links}
          source={saveSource}
          kindHint={kindHint}
          className="bm-card__magnet bm-card__magnet--primary"
          onToast={setMsg}
        />
      </footer>
      <AppMsg onDismiss={() => setMsg('')}>{msg}</AppMsg>
    </article>
  );
}

export const ResourceCard = memo(ResourceCardInner);
