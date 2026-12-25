'use client';

import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Copy } from 'lucide-react';
import {
  fetchMagnetDetail,
  fetchMagnetPreview,
  type MagnetHit,
  type P115SaveSource,
} from '@/lib/api';
import { copyText } from '@/lib/clipboard';
import { formatByteSize, formatDate } from '@/lib/format';
import { AppMsg } from '@/components/ui/AppMsg';
import { P115SaveButton } from '@/features/home/P115SaveButton';
import {
  CopyableCode,
  KvRow,
  PreviewGrid,
  PreviewPlaceholder,
} from '@/features/home/ResourceDetailBody';
import { BitmagnetFileList } from './BitmagnetFileList';

function magnetOf(item: MagnetHit) {
  return (item.magnet_uri || item.magnet || item.magnets?.[0] || '').trim();
}

/** Bitmagnet 详情：与色花 / 聚合搜索详情共用同一套帖子信息 + 资源卡片模板 */
export function BitmagnetDetailBody({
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
  const detailQuery = useQuery({
    queryKey: ['magnet', 'detail', hash],
    queryFn: ({ signal }) => fetchMagnetDetail(hash, signal),
    staleTime: 60 * 1000,
    retry: 1,
  });
  const item = detailQuery.data ?? null;
  const error = detailQuery.isError
    ? detailQuery.error instanceof Error
      ? detailQuery.error.message
      : '加载失败'
    : '';
  const loading = detailQuery.isPending;

  const previewQuery = useQuery({
    queryKey: ['magnet', 'preview', hash],
    queryFn: ({ signal }) => fetchMagnetPreview(hash, signal),
    staleTime: 60 * 1000,
    retry: 0,
  });
  const previewImages = (previewQuery.data?.screenshots || [])
    .map((s) => (s.screenshot || '').trim())
    .filter(Boolean);

  async function onCopy(text: string, success = '已复制') {
    if (!text?.trim()) {
      setMsg('暂无内容可复制');
      return;
    }
    const ok = await copyText(text);
    setMsg(ok ? success : '复制失败');
  }

  if (loading) return <p className="app-loading">加载中…</p>;
  if (error) return <div className="app-error">{error}</div>;
  if (!item) return null;

  const name = item.name || item.title || hash;
  const infoHash = (item.hash || hash).toLowerCase();
  const magnet = magnetOf(item);
  const link = magnet || `magnet:?xt=urn:btih:${infoHash}`;
  const count = item.files_count ?? item.fileCount ?? item.files?.length ?? 0;
  const created = item.created_at || 0;

  return (
    <div className="bm-detail">
      {msg ? <AppMsg onDismiss={() => setMsg('')}>{msg}</AppMsg> : null}

      <h1 className="bm-detail__title allow-select">{name}</h1>

      <div className="bm-detail__stack">
        <section className="bm-card">
          <header className="bm-card__head bm-card__head--static">帖子信息</header>
          <div className="bm-card__body">
            <div className="bm-kv">
              <KvRow label="大小">{formatByteSize(item.size || 0)}</KvRow>
              <KvRow label="文件">{count}</KvRow>
              <KvRow label="创建">{formatDate(created)}</KvRow>
              <KvRow label="Hash">
                <CopyableCode
                  value={infoHash}
                  onCopy={(v) => void onCopy(v, '已复制 Hash')}
                />
              </KvRow>
            </div>
          </div>
        </section>

        <article className="bm-card bm-resource-card">
          <header className="bm-card__head bm-card__head--static bm-resource-card__head">
            <span className="bm-resource-card__title">资源 01</span>
            <span className="bm-card__chip bm-resource-card__count">
              链接 {link ? 1 : 0}
            </span>
          </header>
          <div className="bm-card__body bm-resource-card__body">
            <section className="bm-resource-subcard">
              <header className="bm-resource-subcard__head">信息</header>
              <div className="bm-resource-subcard__body">
                <div className="bm-kv">
                  <KvRow label="资源名称">
                    <span className="allow-select">{name}</span>
                  </KvRow>
                  <KvRow label="资源大小">
                    {formatByteSize(item.size || 0)}
                  </KvRow>
                </div>
              </div>
            </section>

            <section className="bm-resource-subcard">
              <header className="bm-resource-subcard__head bm-resource-subcard__head--actions">
                <span>链接</span>
                <div className="bm-card__actions">
                  <P115SaveButton
                    item={{
                      hash: infoHash,
                      name,
                      title: name,
                      ed2k_link: link,
                      ed2k_links: link ? [link] : [],
                      link_kind: 'magnet',
                    }}
                    urls={link ? [link] : []}
                    source={source}
                    kindHint={kindHint}
                    compact
                    onToast={setMsg}
                  />
                  {link ? (
                    <button
                      type="button"
                      className="bm-action-btn"
                      onClick={() => void onCopy(link, '已复制磁力')}
                    >
                      <Copy size={13} strokeWidth={2.25} aria-hidden />
                      复制磁力
                    </button>
                  ) : null}
                </div>
              </header>
              <div className="bm-resource-subcard__body">
                {!link ? (
                  <p className="detail-stub-hint">暂无链接</p>
                ) : (
                  <ul className="bm-card__links">
                    <li className="bm-card__link-row">
                      <span className="bm-card__link-idx" aria-hidden>
                        01.
                      </span>
                      <div className="bm-card__link-main">
                        <span className="bm-card__link-code allow-select">
                          {link}
                        </span>
                        <button
                          type="button"
                          className="bm-card__link-copy"
                          aria-label="复制链接 1"
                          onClick={() => void onCopy(link, '已复制磁力')}
                        >
                          复制代码
                        </button>
                      </div>
                    </li>
                  </ul>
                )}
              </div>
            </section>

            <section className="bm-resource-subcard">
              <header className="bm-resource-subcard__head">图片</header>
              <div className="bm-resource-subcard__body">
                {previewQuery.isPending ? (
                  <PreviewPlaceholder hint="加载中…" />
                ) : previewImages.length > 0 ? (
                  <PreviewGrid images={previewImages} bare />
                ) : (
                  <PreviewPlaceholder hint="暂无图片" />
                )}
              </div>
            </section>

            <section className="bm-resource-subcard">
              <header className="bm-resource-subcard__head">文件列表</header>
              <div className="bm-resource-subcard__body">
                <BitmagnetFileList torrent={item} />
              </div>
            </section>
          </div>
        </article>
      </div>
    </div>
  );
}
