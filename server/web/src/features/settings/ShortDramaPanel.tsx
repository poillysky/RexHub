'use client';

import { useEffect, useState } from 'react';
import { ExternalLink } from 'lucide-react';
import {
  getShortDramaSettings,
  putShortDramaSettings,
  testShortDrama,
} from '@/lib/api';
import { Switch } from '@/components/ui/switch';
import { useAuth } from '@/providers/AuthProvider';
import { cn } from '@/lib/utils';
import { testResultText, usePanelAction } from '@/hooks/usePanelAction';
import { ConnectionPanelShell } from './connection/ConnectionPanelShell';

export function ShortDramaPanel({ onBack }: { onBack: () => void }) {
  const { isAdmin } = useAuth();
  const [enabled, setEnabled] = useState(true);
  const [baseUrl, setBaseUrl] = useState('');
  const [loading, setLoading] = useState(true);
  const { msg, setMsg, busy, run } = usePanelAction();
  // 后端只允许管理员改配置；普通用户只能看状态
  const locked = loading || busy || !isAdmin;

  useEffect(() => {
    let alive = true;
    void (async () => {
      try {
        const d = await getShortDramaSettings();
        if (!alive) return;
        setEnabled(d.enabled !== false);
        setBaseUrl(d.baseUrl || '');
      } catch (e) {
        if (alive) setMsg(e instanceof Error ? e.message : '读取失败');
      } finally {
        if (alive) setLoading(false);
      }
    })();
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const base = baseUrl.trim().replace(/\/+$/, '');
  const linkBase = /^https?:\/\//i.test(base) ? base : '';
  const configured = enabled && Boolean(linkBase);

  async function onTest() {
    if (!base) {
      setMsg('请填写服务地址');
      return;
    }
    await run('测试失败', async () => {
      const r = await testShortDrama({ baseUrl: base });
      const detail = r.ok
        ? `连接成功${r.siteCount ? ` · ${r.siteCount} 个片源（常规 ${r.seriousCount ?? 0} / 私密 ${r.privateCount ?? 0}）` : ''}${r.version ? ` · v${r.version}` : ''}`
        : '连接失败';
      // 成功时展示完整片源统计；失败时优先用后端具体错误
      setMsg(r.ok ? detail : testResultText(r, detail, '连接失败'));
    });
  }

  async function onSave() {
    if (!base) {
      setMsg('请填写服务地址');
      return;
    }
    await run('保存失败', async () => {
      const next = await putShortDramaSettings({ enabled, baseUrl: base });
      setEnabled(next.enabled !== false);
      setBaseUrl(next.baseUrl || base);
      // 通知短剧页刷新片源列表（会绕过前端缓存重新拉取）
      window.dispatchEvent(new Event('rexhub:shortdrama-sites'));
      setMsg('已保存');
    });
  }

  return (
    <ConnectionPanelShell
      title="短剧服务"
      onBack={onBack}
      msg={msg}
      onDismissMsg={() => setMsg('')}
      loading={loading}
      busy={busy}
      onTest={() => void onTest()}
      onSave={() => void onSave()}
      testLabel="测试连接"
      testDisabled={!isAdmin}
      saveDisabled={!isAdmin}
    >
      <div className="svc-panel">
        <ul className="settings-group">
          <li>
            <div className="settings-kv">
              <span className="settings-kv__key">状态</span>
              <span
                className={cn(
                  'settings-nav__status',
                  configured ? 'settings-nav__status--ok' : 'settings-nav__status--warn',
                )}
              >
                {configured ? '已配置' : enabled ? '未完整' : '已停用'}
              </span>
            </div>
          </li>
          <li>
            <div className="settings-nav">
              <span className="settings-nav__icon settings-nav__icon--brand" aria-hidden>
                <img
                  src="/brand/drama/hongguo.png"
                  alt=""
                  width={26}
                  height={26}
                  decoding="async"
                />
              </span>
              <span className="settings-nav__main">
                <span className="settings-nav__title">启用短剧服务</span>
                <span className="settings-nav__desc">聚合短剧 · 常规 / 私密片源</span>
              </span>
              <Switch
                checked={enabled}
                disabled={locked}
                onCheckedChange={setEnabled}
              />
            </div>
          </li>
        </ul>

        <p className="settings-group-label">连接信息</p>
        <section className="app-section">
          <div className="app-section-body">
            <label className="app-field">
              <span className="app-label">服务地址</span>
              <input
                className="allow-select"
                placeholder="http://192.168.2.38:8787"
                value={baseUrl}
                onChange={(e) => setBaseUrl(e.target.value)}
                autoCapitalize="off"
                autoCorrect="off"
                autoComplete="off"
                spellCheck={false}
                disabled={locked}
              />
            </label>
          </div>
        </section>

        <p className="settings-group-label">服务入口</p>
        <section className="app-section">
          <div className="app-section-body">
            {linkBase ? (
              <a
                className="settings-kv settings-kv--link allow-select"
                href={linkBase}
                target="_blank"
                rel="noreferrer"
              >
                <span className="settings-kv__key">聚合短剧服务</span>
                <span className="settings-kv__val">
                  <span className="settings-kv__url">{linkBase}</span>
                  <ExternalLink size={13} strokeWidth={2.2} />
                </span>
              </a>
            ) : (
              <div className="settings-kv">
                <span className="settings-kv__key">聚合短剧服务</span>
                <span className="settings-kv__val">填写 http(s) 地址后显示</span>
              </div>
            )}
          </div>
        </section>
        <p className="app-hint">
          短剧内容由独立的 drama-hub 服务提供；保存后短剧页按「常规 / 私密」展示片源。
        </p>
      </div>
    </ConnectionPanelShell>
  );
}
