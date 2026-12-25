'use client';

import { FolderOpen, RefreshCw, ShieldCheck } from 'lucide-react';
import type { CSSProperties } from 'react';
import { cn } from '@/lib/utils';
import { folderDisplayName, SAVE_SOURCES } from './format';
import { P115LoginCard } from './P115LoginCard';
import type { P115PanelState } from './useP115Panel';

function SourceRow({
  label,
  name,
  cid,
  disabled,
  onChange,
  onClear,
}: {
  label: string;
  name: string;
  cid?: string;
  disabled: boolean;
  onChange: () => void;
  onClear?: () => void;
}) {
  return (
    <li>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <button
          type="button"
          className="settings-nav"
          style={{ flex: 1, minWidth: 0 }}
          onClick={onChange}
          disabled={disabled}
        >
          <span className="settings-nav__icon settings-nav__icon--orange" aria-hidden>
            <FolderOpen size={14} strokeWidth={2.25} />
          </span>
          <span className="settings-nav__main">
            <span className="settings-nav__title">{label}</span>
            <span className="settings-nav__desc allow-select">
              {cid != null ? `${name}（CID ${cid || '0'}）` : name}
            </span>
          </span>
          <span className="settings-inline-action">更改</span>
        </button>
        {onClear ? (
          <button
            type="button"
            className="settings-inline-action p115-clear-link"
            disabled={disabled}
            onClick={onClear}
          >
            清除
          </button>
        ) : null}
      </div>
    </li>
  );
}

export function P115Overview({ p }: { p: P115PanelState }) {
  const {
    quotaLoading,
    locked,
    settingsLocked,
    refreshStatus,
    quotaUsed,
    quotaUsedRatio,
    quota,
    quotaTotal,
    quotaError,
    spaceRatio,
    spaceUsedText,
    spaceTotalText,
    targets,
    makerTargets,
    makerKinds,
    account,
    configured,
    browseFolders,
    onClearMakerTarget,
    onClearTarget,
  } = p;

  const vipLabel = account?.vip_forever
    ? '永久会员'
    : account?.vip_active
      ? account.vip_expire
        ? `会员至 ${account.vip_expire}`
        : '会员'
      : '普通用户';

  return (
    <div className="p115-console__pane">
      {!configured ? <P115LoginCard p={p} /> : null}
      {!configured ? null : (
        <>
      <section className="p115-account" aria-label="115 账号">
        <span
          className={cn(
            'p115-account__avatar',
            account?.vip_active && 'p115-account__avatar--vip',
            !account?.avatar && 'p115-account__avatar--fallback',
          )}
          aria-hidden
        >
          {/* 头像加载/刷新期间保留首字母占位，避免圆形头像区域闪空 */}
          <span className="p115-account__avatar-fallback">
            {account?.username ? account.username.slice(0, 1).toUpperCase() : '115'}
          </span>
          {account?.avatar ? (
            // 115 CDN 头像
            <img src={account.avatar} alt="" referrerPolicy="no-referrer" />
          ) : null}
        </span>
        <div className="p115-account__main">
          <div className="p115-account__name">{account?.username || '115 账号'}</div>
          <div className="p115-account__meta">
            <span className={cn('p115-chip', account?.vip_active ? 'p115-chip--vip' : null)}>
              {vipLabel}
            </span>
            <span className="p115-chip p115-chip--ok">
              <ShieldCheck size={11} strokeWidth={2.5} aria-hidden />
              已登录
            </span>
          </div>
        </div>
        <button
          type="button"
          className="p115-account__refresh"
          disabled={quotaLoading || locked}
          onClick={() => void refreshStatus({ reloadAccount: true })}
          aria-label="刷新 115 状态"
        >
          <RefreshCw
            size={14}
            strokeWidth={2.25}
            className={cn(quotaLoading && 'p115-spin')}
            aria-hidden
          />
        </button>
      </section>

      <div className="p115-stats__grid">
        <div className="p115-stat">
          <div className="p115-stat__top">
            <span className="p115-stat__label">网盘空间</span>
            <span
              className="p115-stat__pct p115-stat__pct--heat"
              style={{ '--fill': spaceRatio ?? 0 } as CSSProperties}
            >
              {spaceRatio != null ? `${Math.round(spaceRatio * 100)}%` : ''}
            </span>
          </div>
          <div className="p115-stat__value allow-select">
            {spaceUsedText ? (
              <>
                <strong
                  className="p115-stat__used"
                  style={{ '--fill': spaceRatio ?? 0 } as CSSProperties}
                >
                  {spaceUsedText}
                </strong>
                <span className="p115-stat__den"> 已用</span>
              </>
            ) : (
              <span className="p115-stat__muted">
                {quotaLoading ? '读取中…' : '暂无数据'}
              </span>
            )}
          </div>
          {spaceRatio != null ? (
            <div
              className="p115-quota-bar p115-quota-bar--heat"
              style={{ '--fill': spaceRatio } as CSSProperties}
              role="meter"
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={Math.round(spaceRatio * 100)}
              aria-label="网盘已用空间"
            >
              <span style={{ width: `${Math.round(spaceRatio * 100)}%` }} />
            </div>
          ) : (
            <div className="p115-quota-bar p115-quota-bar--empty" aria-hidden>
              <span style={{ width: '0%' }} />
            </div>
          )}
          <p className="p115-stat__hint allow-select">
            {spaceUsedText && spaceTotalText
              ? `已用 ${spaceUsedText}，共 ${spaceTotalText}`
              : '容量占用'}
          </p>
        </div>

        <div className="p115-stat">
          <div className="p115-stat__top">
            <span className="p115-stat__label">云转存</span>
            <span
              className="p115-stat__pct p115-stat__pct--heat"
              style={{ '--fill': quotaUsedRatio ?? 0 } as CSSProperties}
            >
              {quotaUsedRatio != null ? `${Math.round(quotaUsedRatio * 100)}%` : ''}
            </span>
          </div>
          <div className="p115-stat__value allow-select">
            {quotaLoading && quotaUsed == null ? (
              <span className="p115-stat__muted">读取中…</span>
            ) : quotaUsed != null ? (
              <>
                <strong
                  className="p115-stat__used"
                  style={{ '--fill': quotaUsedRatio ?? 0 } as CSSProperties}
                >
                  {quotaUsed}
                </strong>
                {quotaTotal != null ? (
                  <span className="p115-stat__den"> / {quotaTotal}</span>
                ) : null}
              </>
            ) : (
              <span className="p115-stat__muted">{quotaError || '暂无数据'}</span>
            )}
          </div>
          {quotaUsedRatio != null ? (
            <div
              className="p115-quota-bar p115-quota-bar--heat"
              style={{ '--fill': quotaUsedRatio } as CSSProperties}
              role="meter"
              aria-valuemin={0}
              aria-valuemax={quotaTotal ?? 0}
              aria-valuenow={quotaUsed ?? 0}
              aria-label="云转存已用任务额度"
            >
              <span style={{ width: `${Math.round(quotaUsedRatio * 100)}%` }} />
            </div>
          ) : (
            <div className="p115-quota-bar p115-quota-bar--empty" aria-hidden>
              <span style={{ width: '0%' }} />
            </div>
          )}
          <p className="p115-stat__hint allow-select">
            {quota != null ? `已用任务额度，剩余 ${quota}` : '已用任务额度'}
          </p>
        </div>
      </div>

      {(
        [
          { label: '搜索', keys: ['search', 'paste', 'boards'] as const },
          { label: '影视', keys: ['media', 'movie', 'tv'] as const },
          { label: '片商', keys: ['maker'] as const },
        ] as const
      ).map((group) => (
        <div key={group.label}>
          <p className="settings-group-label">{group.label}</p>
          <ul className="settings-group">
            {group.keys.map((key) => {
              const src = SAVE_SOURCES.find((s) => s.key === key);
              if (!src) return null;
              const target = targets[src.key];
              const hasTarget = target.folderCid !== '0' || Boolean(target.folderName);
              return (
                <SourceRow
                  key={src.key}
                  label={src.label}
                  name={folderDisplayName(target)}
                  cid={target.folderCid}
                  disabled={settingsLocked}
                  onChange={() => void browseFolders(src.key, target.folderCid || '0')}
                  onClear={hasTarget ? () => void onClearTarget(src.key) : undefined}
                />
              );
            })}
            {group.label === '片商' && makerKinds.length > 0
              ? makerKinds.map((kind) => {
                  const t = makerTargets[kind.id];
                  const configured = Boolean(t && (t.folderCid || t.folderName));
                  return (
                    <SourceRow
                      key={kind.id}
                      label={kind.label || kind.id}
                      name={
                        configured
                          ? folderDisplayName(t)
                          : '未配置（归入片商目录）'
                      }
                      cid={configured ? t.folderCid : undefined}
                      disabled={settingsLocked}
                      onChange={() =>
                        void browseFolders(
                          `kind:${kind.id}`,
                          configured ? t.folderCid || '0' : '0',
                        )
                      }
                      onClear={
                        configured
                          ? () => void onClearMakerTarget(kind.id)
                          : undefined
                      }
                    />
                  );
                })
              : null}
          </ul>
        </div>
      ))}
        </>
      )}
    </div>
  );
}
