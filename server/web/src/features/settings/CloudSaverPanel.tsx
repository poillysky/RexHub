'use client';

import { useEffect, useState } from 'react';
import {
  getCloudSaverSettings,
  putCloudSaverSettings,
  testCloudSaver,
} from '@/lib/api';
import { Switch } from '@/components/ui/switch';
import { useAuth } from '@/providers/AuthProvider';
import { cn } from '@/lib/utils';
import { usePanelAction } from '@/hooks/usePanelAction';
import { ConnectionPanelShell } from './connection/ConnectionPanelShell';

export function CloudSaverPanel({ onBack }: { onBack: () => void }) {
  const { isAdmin } = useAuth();
  const [enabled, setEnabled] = useState(true);
  const [baseUrl, setBaseUrl] = useState('');
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [hasPassword, setHasPassword] = useState(false);
  const [timeoutSec, setTimeoutSec] = useState('60');
  const [loading, setLoading] = useState(true);
  const { msg, setMsg, busy, run } = usePanelAction();
  // 后端只允许管理员改配置；普通用户只能看状态
  const locked = loading || busy || !isAdmin;

  useEffect(() => {
    let alive = true;
    void (async () => {
      try {
        const d = await getCloudSaverSettings();
        if (!alive) return;
        setEnabled(d.enabled !== false);
        setBaseUrl(d.baseUrl || '');
        setUsername(d.username || '');
        setHasPassword(Boolean(d.hasPassword));
        setTimeoutSec(String(d.timeoutSec ?? 60));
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
  const validBase = /^https?:\/\//i.test(base);
  const configured = enabled && validBase && Boolean(username.trim()) && hasPassword;

  function precheck(): { url: string; timeout: number } | null {
    const url = baseUrl.trim();
    if (!url) {
      setMsg('请填写服务地址');
      return null;
    }
    try {
      const u = new URL(url);
      if ((u.protocol !== 'http:' && u.protocol !== 'https:') || !u.hostname) {
        setMsg('请填写 http(s):// 完整服务地址');
        return null;
      }
    } catch {
      setMsg('请填写 http(s):// 完整服务地址');
      return null;
    }
    const rawT = timeoutSec.trim();
    const timeout = /^\d+$/.test(rawT) ? Number(rawT) : NaN;
    if (!Number.isInteger(timeout) || timeout < 8 || timeout > 180) {
      setMsg('超时需在 8 到 180 秒之间');
      return null;
    }
    return { url, timeout };
  }

  async function onTest() {
    const checked = precheck();
    if (!checked) return;
    await run('测试失败', async () => {
      // 只验证登录，不落库；密码留空时后端沿用已存密码
      const r = await testCloudSaver({
        baseUrl: checked.url,
        username: username.trim(),
        password: password.trim() ? password : undefined,
        timeoutSec: checked.timeout,
      });
      setMsg(r.ok ? '登录成功' : r.message || '登录失败');
    });
  }

  async function onSave() {
    const checked = precheck();
    if (!checked) return;
    const url = checked.url;
    const user = username.trim();
    if (!user) {
      setMsg('请填写用户名');
      return;
    }
    if (!password.trim() && !hasPassword) {
      setMsg('请填写密码');
      return;
    }
    await run('保存失败', async () => {
      const next = await putCloudSaverSettings({
        enabled,
        baseUrl: url,
        username: user,
        password: password,
        timeoutSec: checked.timeout,
        note: '',
      });
      setEnabled(next.enabled !== false);
      setBaseUrl(next.baseUrl || url);
      setUsername(next.username || user);
      setHasPassword(Boolean(next.hasPassword));
      setPassword('');
      setTimeoutSec(String(next.timeoutSec ?? 60));
      setMsg('已保存');
    });
  }

  return (
    <ConnectionPanelShell
      title="CloudSaver"
      onBack={onBack}
      msg={msg}
      onDismissMsg={() => setMsg('')}
      loading={loading}
      busy={busy}
      onTest={() => void onTest()}
      onSave={() => void onSave()}
      testLabel="测试登录"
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
              <img src="/brand/cloudsaver.png" alt="" width={26} height={26} decoding="async" />
            </span>
            <span className="settings-nav__main">
              <span className="settings-nav__title">启用 CloudSaver</span>
              <span className="settings-nav__desc">影视详情、CS 按钮</span>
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
            <span className="app-label">地址</span>
            <input
              className="allow-select"
              placeholder="https://cloudsaver.example.com"
              value={baseUrl}
              onChange={(e) => setBaseUrl(e.target.value)}
              autoCapitalize="off"
              autoCorrect="off"
              autoComplete="off"
              spellCheck={false}
              disabled={locked}
            />
          </label>
          <label className="app-field">
            <span className="app-label">超时（秒）</span>
            <input
              className="allow-select"
              inputMode="numeric"
              placeholder="60"
              value={timeoutSec}
              onChange={(e) => setTimeoutSec(e.target.value)}
              disabled={locked}
            />
          </label>
        </div>
      </section>

      <p className="settings-group-label">登录凭据</p>
      <section className="app-section">
        <div className="app-section-body">
          <label className="app-field">
            <span className="app-label">用户名</span>
            <input
              className="allow-select"
              placeholder="CloudSaver 登录名"
              value={username}
              onChange={(e) => setUsername(e.target.value)}
              autoCapitalize="off"
              autoCorrect="off"
              autoComplete="username"
              spellCheck={false}
              disabled={locked}
            />
          </label>
          <label className="app-field">
            <span className="app-label">密码</span>
            <input
              type="password"
              className="allow-select"
              placeholder={hasPassword ? '已保存，留空不改' : 'CloudSaver 密码'}
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              autoComplete="current-password"
              disabled={locked}
            />
          </label>
        </div>
      </section>
      </div>
    </ConnectionPanelShell>
  );
}
