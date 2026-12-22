'use client';

import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  CloudUpload,
  Folder,
  KeyRound,
  Link2,
  Loader2,
} from 'lucide-react';
import { AppPush } from '@/components/ui/AppPush';
import { AppMsg } from '@/components/ui/AppMsg';
import { getP115, type P115Config, type P115SaveSource } from '@/lib/api';
import { extractPasteLinks, extractPastePassword, COMMON_EXTRACT_PASSWORDS } from '@/lib/p115Paste';
import {
  runP115Save,
  SHARE_CHUNK_SIZE,
  OFFLINE_CHUNK_SIZE,
  type P115SaveProgress,
} from '@/lib/p115SaveClient';
import { linkKindOf } from '@/lib/detailResource';
import { useTabNavigation } from '@/shell';

type FolderHint = {
  configured: boolean;
  folderCid: string;
  folderName: string;
};

/** 从 115 配置取搜索目录（兼容顶层旧字段） */
function folderFor(data: P115Config, source: P115SaveSource): FolderHint {
  const configured = Boolean(data.configured);
  if (source === 'search') {
    const t = data.targets?.search;
    return {
      configured,
      folderCid: String(t?.folderCid || data.folderCid || '0'),
      folderName: String(t?.folderName || data.folderName || ''),
    };
  }
  const t = data.targets?.[source];
  if (!t) return { configured, folderCid: '0', folderName: '' };
  return {
    configured,
    folderCid: String(t.folderCid || '0'),
    folderName: String(t.folderName || ''),
  };
}

/** 粘贴转存 115 — 全屏 push（首页入口：固定直存搜索目录） */
const LINK_KIND_LABEL: Record<string, string> = {
  magnet: '磁力',
  ed2k: 'ED2K',
  '115share': '115 分享',
};
export function P115PastePanel({ onBack }: { onBack: () => void }) {
  const tabCtx = useTabNavigation();
  const activeTab = tabCtx?.activeTab;
  const [paste, setPaste] = useState('');
  const [password, setPassword] = useState('');
  const [loading, setLoading] = useState(false);
  const [progress, setProgress] = useState<P115SaveProgress | null>(null);
  const [folder, setFolder] = useState<FolderHint | null>(null);
  const [configFailed, setConfigFailed] = useState(false);
  const [msg, setMsg] = useState('');
  // 首页粘贴页只进搜索目录；影视/片商走详情页「转存 115」
  const source: P115SaveSource = 'search';

  useEffect(() => {
    // 面板可能在其他 Tab 改完配置后仍保持挂载，切回首页时重新读取最新目录
    if (activeTab && activeTab !== '/') return;
    let cancelled = false;
    setConfigFailed(false);
    void getP115()
      .then((data) => {
        if (cancelled) return;
        setFolder(folderFor(data, source));
      })
      .catch(() => {
        if (cancelled) return;
        // 请求失败不等于「未配置」，分开提示
        setFolder(null);
        setConfigFailed(true);
      });
    return () => {
      cancelled = true;
    };
  }, [source, activeTab]);

  const links = useMemo(() => extractPasteLinks(paste), [paste]);
  const inferredPassword = useMemo(() => extractPastePassword(paste), [paste]);
  const effectivePassword = password.trim() || inferredPassword || '';
  const shareCount = links.filter((u) => linkKindOf(u) === '115share').length;
  const offlineCount = links.length - shareCount;
  const willTag = offlineCount > 0 && Boolean(effectivePassword);

  // 分批数：分享 20/批、离线 50/批，与 runP115Save 内部切分一致
  const batchTotal =
    Math.ceil(shareCount / SHARE_CHUNK_SIZE) +
    Math.ceil(offlineCount / OFFLINE_CHUNK_SIZE);

  const hasCookie = Boolean(folder?.configured);
  const folderOk = hasCookie;
  const folderLabel = hasCookie
    ? folder?.folderName ||
      (folder?.folderCid === '0' ? '根目录' : `CID ${folder?.folderCid}`)
    : configFailed
      ? '读取失败'
      : '未配置';
  const destTitle = hasCookie ? folderLabel : '云下载';

  const onSubmit = useCallback(async () => {
    if (!links.length) {
      setMsg('请粘贴磁力 / ED2K / 115 分享链接');
      return;
    }
    setLoading(true);
    setProgress(null);
    try {
      const result = await runP115Save({
        urls: links,
        password: effectivePassword || undefined,
        source: 'search',
        onProgress: setProgress,
      });
      if (!result.ok) {
        setMsg(result.message);
        if (result.needConfig) {
          window.setTimeout(() => {
            onBack();
            tabCtx?.scrollToTab('/settings');
          }, 1200);
        }
        return;
      }
      setMsg(result.message || '转存成功');
      window.setTimeout(() => onBack(), 2200);
    } catch (err) {
      setMsg(err instanceof Error ? err.message : '转存失败');
    } finally {
      setLoading(false);
      setProgress(null);
    }
  }, [effectivePassword, links, onBack, tabCtx]);

  return (
    <AppPush title="115 转存" onBack={onBack}>
      <div className="p115-paste-page">
        {msg ? <AppMsg onDismiss={() => setMsg('')}>{msg}</AppMsg> : null}

        <p className="p115-paste__section">目标目录</p>
        <div className={`p115-paste__card${folderOk ? '' : ' is-warn'}`}>
          <div className="p115-paste__dir">
            <span
              className={`p115-paste__ico${folderOk ? ' p115-paste__ico--orange' : ' p115-paste__ico--mute'}`}
              aria-hidden
            >
              <Folder size={18} strokeWidth={2.2} />
            </span>
            <div className="p115-paste__dir-main">
              <span className="p115-paste__dir-title">{destTitle}</span>
              <span className="p115-paste__dir-sub">
                {!hasCookie
                  ? configFailed
                    ? '配置读取失败，请检查网络后重试；仍可直接转存'
                    : '请到更多 → 115 填写 Cookie，并设置搜索转存目录'
                  : willTag
                    ? `直存${destTitle} · 转存后自动标注密码`
                    : `直存${destTitle} · 离线 / 分享转存`}
              </span>
            </div>
            <span className={`p115-paste__badge${folderOk ? ' is-ok' : ' is-warn'}`}>
              {folderOk ? '已就绪' : configFailed ? '读取失败' : '需配置'}
            </span>
          </div>
        </div>

        <p className="p115-paste__section">粘贴内容</p>
        <div className="p115-paste__card">
          <label className="p115-paste__row p115-paste__row--stack">
            <span className="p115-paste__row-label">
              <Link2 size={14} strokeWidth={2.2} aria-hidden />
              链接
            </span>
            <textarea
              className="p115-paste__textarea allow-select"
              rows={6}
              value={paste}
              placeholder={'magnet / ed2k / 115 分享\n可附带：解压密码：xxxx'}
              enterKeyHint="done"
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              onChange={(e) => setPaste(e.target.value)}
            />
          </label>
          <label className="p115-paste__row">
            <span className="p115-paste__row-label">
              <KeyRound size={14} strokeWidth={2.2} aria-hidden />
              密码
            </span>
            <input
              className="p115-paste__input allow-select"
              value={password}
              placeholder={
                inferredPassword
                  ? `已识别：${inferredPassword}`
                  : '可选 · 解压 / 访问码'
              }
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              onChange={(e) => setPassword(e.target.value)}
            />
          </label>
          <div
            className="p115-paste__pwd-presets"
            role="group"
            aria-label="常用解压密码"
          >
            {COMMON_EXTRACT_PASSWORDS.map((pwd) => {
              const active = password.trim() === pwd;
              return (
                <button
                  key={pwd}
                  type="button"
                  className={`p115-paste__pwd-chip${active ? ' is-active' : ''}`}
                  aria-pressed={active}
                  onClick={() => setPassword(active ? '' : pwd)}
                >
                  {pwd}
                </button>
              );
            })}
          </div>
        </div>

        {links.length > 0 ? (
          <div className="p115-paste__chips" aria-live="polite">
            <span className="p115-paste__chip">{links.length} 条链接</span>
            {shareCount ? (
              <span className="p115-paste__chip p115-paste__chip--share">
                分享 {shareCount}
              </span>
            ) : null}
            {offlineCount ? (
              <span className="p115-paste__chip p115-paste__chip--offline">
                离线 {offlineCount}
              </span>
            ) : null}
            {willTag ? (
              <span className="p115-paste__chip p115-paste__chip--extract">密码标注</span>
            ) : null}
            {batchTotal > 1 ? (
              <span className="p115-paste__chip p115-paste__chip--extract">
                分 {batchTotal} 批
              </span>
            ) : null}
          </div>
        ) : paste.trim() ? (
          <p className="p115-paste__meta p115-paste__meta--warn">未识别到可用链接</p>
        ) : null}

        {links.length > 0 ? (
          <div className="p115-paste__links" aria-label="已识别链接">
            {links.map((url, index) => {
              const kind = linkKindOf(url);
              return (
                <div className="p115-paste__link" key={`${index}-${url}`}>
                  <span className="p115-paste__link-index">{index + 1}</span>
                  <span
                    className={`p115-paste__link-kind p115-paste__link-kind--${kind}`}
                  >
                    {LINK_KIND_LABEL[kind] || '链接'}
                  </span>
                  <span
                    className="p115-paste__link-url allow-select"
                    title={url}
                  >
                    {url}
                  </span>
                </div>
              );
            })}
          </div>
        ) : null}

        {batchTotal > 1 ? (
          <p className="p115-paste__meta">
            {loading && progress
              ? `正在提交第 ${Math.min(progress.done + 1, batchTotal)}/${batchTotal} 批（${progress.phase === 'share' ? '115 分享' : '离线'}）`
              : `链接较多，将自动分 ${batchTotal} 批提交：分享每批 ${SHARE_CHUNK_SIZE} 条，离线每批 ${OFFLINE_CHUNK_SIZE} 条`}
          </p>
        ) : null}

        <div className="p115-paste-page__cta">
          <button
            type="button"
            className="p115-paste-page__submit"
            disabled={loading || !links.length}
            onClick={() => void onSubmit()}
          >
            {loading ? (
              <Loader2 size={18} strokeWidth={2.2} className="p115-paste__spin" aria-hidden />
            ) : (
              <CloudUpload size={18} strokeWidth={2.2} aria-hidden />
            )}
            <span>
              {loading
                ? batchTotal > 1 && progress
                  ? `转存中 ${Math.min(progress.done + 1, batchTotal)}/${batchTotal}`
                  : '转存中…'
                : willTag
                  ? `转存到${destTitle}并标注密码`
                  : `转存到${destTitle}`}
            </span>
          </button>
        </div>
      </div>
    </AppPush>
  );
}
