'use client';

import { useState, type ReactNode } from 'react';
import { Copy } from 'lucide-react';
import { copyText } from '@/lib/clipboard';
import type { P115SaveSource, ScopeSearchItem } from '@/lib/api';
import { AppMsg } from '@/components/ui/AppMsg';
import {
  scopeCopyTarget,
  scopeLinkKind,
  scopeLinkRows,
  scopeResourceItem,
  scopeSaveItem,
  scopeUrls,
} from './ScopeResultList';
import { P115SaveButton } from './P115SaveButton';
import { PreviewPlaceholder } from './ResourceDetailBody';

function Kv({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="bm-kv__row">
      <span className="bm-kv__k">{label}</span>
      <span className="bm-kv__v">{children}</span>
    </div>
  );
}

/** 范围搜索结果详情：AVDB / CloudSaver 等无本地 hash 的条目展示自身信息与链接。 */
const SCOPE_LINK_KIND_LABEL: Record<ReturnType<typeof scopeLinkKind>, string> = {
  magnet: '磁力',
  ed2k: 'ED2K',
  '115share': '115 分享',
  other: 'HTTP/FTP 离线',
};

export function ScopeDetailBody({
  item,
  source,
  kindHint,
}: {
  item: ScopeSearchItem;
  /** 转存目录：影视 → media，片商 → maker */
  source: P115SaveSource;
  kindHint?: string;
}) {
  const [msg, setMsg] = useState('');
  const [coverGone, setCoverGone] = useState(false);
  const rows = scopeLinkRows(item);
  const allCopy = scopeCopyTarget(item);
  const resourceName = scopeResourceItem(item).name || item.title;
  // AVDB 封面 CDN 为加扰字节流，必须走服务端 img-proxy 解码
  const coverSrc = item.thumbUrl
    ? `/api/makers/image?${new URLSearchParams({
        url: item.thumbUrl,
        w: '960',
      }).toString()}`
    : '';

  async function onCopy(text: string, okText = '已复制链接') {
    if (!text) {
      setMsg('没有可复制的链接');
      return;
    }
    const ok = await copyText(text);
    setMsg(ok ? okText : '复制失败');
  }

  return (
    <div className="bm-detail">
      <h1 className="bm-detail__title allow-select">{item.title}</h1>
      <div className="bm-detail__stack">
        <section className="bm-card">
          <header className="bm-card__head bm-card__head--static">帖子信息</header>
          <div className="bm-card__body">
            <div className="bm-kv">
              <Kv label="来源">{item.sourceLabel}</Kv>
              {item.sizeBytes ? <Kv label="大小">{item.sizeLabel}</Kv> : null}
              {item.publishedAt ? (
                <Kv label="发布时间">{item.publishedAt}</Kv>
              ) : null}
              <Kv label="类型">{SCOPE_LINK_KIND_LABEL[scopeLinkKind(item)]}</Kv>
              {item.hash ? (
                <Kv label="Hash">
                  <span className="allow-select">{item.hash}</span>
                </Kv>
              ) : null}
            </div>
          </div>
        </section>

        <article className="bm-card bm-resource-card">
          <header className="bm-card__head bm-card__head--static bm-resource-card__head">
            <span className="bm-resource-card__title">资源 01</span>
            <span className="bm-card__chip bm-resource-card__count">
              链接 {scopeUrls(item).length}
            </span>
          </header>
          <div className="bm-card__body bm-resource-card__body">
            <section className="bm-resource-subcard">
              <header className="bm-resource-subcard__head">信息</header>
              <div className="bm-resource-subcard__body">
                <div className="bm-kv">
                  <Kv label="资源名称">
                    <span className="allow-select">{resourceName}</span>
                  </Kv>
                  {item.sizeBytes ? (
                    <Kv label="资源大小">{item.sizeLabel}</Kv>
                  ) : null}
                </div>
              </div>
            </section>

            <section className="bm-resource-subcard">
              <header className="bm-resource-subcard__head bm-resource-subcard__head--actions">
                <span>链接</span>
                <div className="bm-card__actions">
                  <P115SaveButton
                    item={scopeSaveItem(item)}
                    urls={scopeUrls(item)}
                    source={source}
                    kindHint={kindHint}
                    className="bm-action-btn bm-action-btn--save"
                    onToast={setMsg}
                  />
                  {allCopy ? (
                    <button
                      type="button"
                      className="bm-action-btn"
                      onClick={() => void onCopy(allCopy)}
                    >
                      <Copy size={13} strokeWidth={2.25} aria-hidden />
                      复制全部 ({rows.length})
                    </button>
                  ) : null}
                </div>
              </header>
              <div className="bm-resource-subcard__body">
                {rows.length === 0 ? (
                  <p className="detail-stub-hint">暂无链接</p>
                ) : (
                  <ul className="bm-card__links">
                    {rows.map((row, index) => (
                      <li
                        key={`${row.url}-${index}`}
                        className="bm-card__link-row"
                      >
                        <span className="bm-card__link-idx" aria-hidden>
                          {String(index + 1).padStart(2, '0')}.
                        </span>
                        <div className="bm-card__link-main">
                          <span className="bm-card__link-code allow-select">
                            {row.url}
                          </span>
                          {row.password ? (
                            <span className="bm-card__link-note">
                              提取码 {row.password}
                            </span>
                          ) : null}
                          <button
                            type="button"
                            className="bm-card__link-copy"
                            aria-label={`复制链接 ${index + 1}`}
                            onClick={() => void onCopy(row.url, '已复制')}
                          >
                            复制代码
                          </button>
                        </div>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            </section>

            <section className="bm-resource-subcard">
              <header className="bm-resource-subcard__head">图片</header>
              <div className="bm-resource-subcard__body">
                {coverSrc && !coverGone ? (
                  <div className="detail-preview-grid detail-preview-grid--single">
                    <span className="detail-preview-grid__slot detail-preview-grid__slot--full">
                      <img
                        className="detail-preview-grid__img"
                        src={coverSrc}
                        alt=""
                        loading="lazy"
                        decoding="async"
                        onError={() => setCoverGone(true)}
                      />
                    </span>
                  </div>
                ) : (
                  <PreviewPlaceholder single hint="暂无图片" />
                )}
              </div>
            </section>
          </div>
        </article>
      </div>
      <AppMsg onDismiss={() => setMsg('')}>{msg}</AppMsg>
    </div>
  );
}
