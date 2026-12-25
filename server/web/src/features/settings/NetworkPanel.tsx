'use client';

import { useEffect, useState } from 'react';
import {
  getNetwork,
  putNetwork,
  testFlareSolverr,
  testNetwork,
  type NetworkConfig,
} from '@/lib/api';
import { Switch } from '@/components/ui/switch';
import { AppPush } from '@/components/ui/AppPush';
import { AppMsg } from '@/components/ui/AppMsg';
import { useAuth } from '@/providers/AuthProvider';
import { cn } from '@/lib/utils';
import { testResultText, usePanelAction } from '@/hooks/usePanelAction';

export type AddrResult =
  | { ok: true; scheme: string; hostPort: string; url: string }
  | { ok: false };

const PROXY_SCHEMES = ['http', 'https', 'socks4', 'socks5'];
const FLARE_SCHEMES = ['http', 'https'];

/**
 * 解析 host:port（或带 scheme 前缀的地址）。
 * 端口从原始 authority 提取，避免 URL.port 把显式 :80/:443 归一为空导致误判。
 */
export function parseAddr(
  raw: string,
  allowed: string[],
  fallbackScheme = 'http',
): AddrResult {
  const s = raw.trim();
  if (!s) return { ok: true, scheme: fallbackScheme, hostPort: '', url: '' };
  const schemeMatch = s.match(/^([a-z][a-z0-9+.-]*):\/\//i);
  const explicitScheme = (schemeMatch?.[1] || '').toLowerCase();
  if (explicitScheme && !allowed.includes(explicitScheme)) return { ok: false };
  const scheme = explicitScheme || fallbackScheme;
  if (!allowed.includes(scheme)) return { ok: false };
  let u: URL;
  try {
    u = new URL(explicitScheme ? s : `${scheme}://${s}`);
  } catch {
    return { ok: false };
  }
  if (!u.hostname) return { ok: false };
  const afterScheme = s.slice(explicitScheme ? explicitScheme.length + 3 : 0);
  const authority = afterScheme.split(/[/?#]/, 1)[0] || '';
  const portMatch = authority.match(/:(\d+)$/);
  if (!portMatch) return { ok: false };
  const port = Number(portMatch[1]);
  if (!Number.isInteger(port) || port < 1 || port > 65535) return { ok: false };
  const bareHost = u.hostname.replace(/^\[|\]$/g, '');
  const host = bareHost.includes(':') ? `[${bareHost}]` : bareHost;
  const hostPort = `${host}:${port}`;
  return { ok: true, scheme, hostPort, url: `${scheme}://${hostPort}` };
}

const PROXY_ADDR_ERROR = '代理地址格式应为 host:port，如 127.0.0.1:7890';
const FLARE_ADDR_ERROR = 'FlareSolverr 地址格式应为 host:port，如 127.0.0.1:8191';

export function NetworkPanel({ onBack }: { onBack: () => void }) {
  const { isAdmin } = useAuth();
  const [proxyAddr, setProxyAddr] = useState('');
  const [proxyScheme, setProxyScheme] = useState('http');
  const [enabled, setEnabled] = useState(false);
  const [flareAddr, setFlareAddr] = useState('');
  const [flareEnabled, setFlareEnabled] = useState(false);
  const [ghApi, setGhApi] = useState('https://api.github.com');
  const [ghToken, setGhToken] = useState('');
  const [ghTokenSet, setGhTokenSet] = useState(false);
  const [ghMirror, setGhMirror] = useState('');
  const [ghPresets, setGhPresets] = useState<{ url: string; label: string }[]>([]);
  const [loading, setLoading] = useState(true);
  const { msg, setMsg, busy, run } = usePanelAction();

  function applyProxy(d: NetworkConfig) {
    setProxyAddr(d.proxyUrl || '');
    setProxyScheme(d.proxyScheme && PROXY_SCHEMES.includes(d.proxyScheme) ? d.proxyScheme : 'http');
    setEnabled(Boolean(d.proxyEnabled));
  }

  function applyFlare(d: NetworkConfig) {
    setFlareAddr(d.flareSolverrUrl || '');
    setFlareEnabled(Boolean(d.flareSolverrEnabled));
  }

  function applyPublic(d: NetworkConfig) {
    applyProxy(d);
    applyFlare(d);
  }

  function applyGithub(d: NetworkConfig) {
    setGhApi(d.githubApiUrl || 'https://api.github.com');
    setGhToken('');
    setGhTokenSet(Boolean(d.githubTokenSet));
    setGhMirror(d.githubMirror || '');
    setGhPresets(d.githubMirrorPresets || []);
  }

  useEffect(() => {
    let alive = true;
    void (async () => {
      setLoading(true);
      try {
        const d = await getNetwork();
        if (!alive) return;
        applyPublic(d);
        applyGithub(d);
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

  async function onToggle(next: boolean) {
    if (!isAdmin) return;
    const addr = parseAddr(proxyAddr, PROXY_SCHEMES, proxyScheme);
    if (!addr.ok) {
      setMsg(PROXY_ADDR_ERROR);
      return;
    }
    if (next && !addr.url) {
      setMsg('请先填写主机和端口');
      return;
    }
    const scheme = addr.hostPort ? addr.scheme : proxyScheme;
    setProxyScheme(scheme);
    await run('保存失败', async () => {
      const saved = await putNetwork({
        proxyUrl: addr.hostPort ? `${scheme}://${addr.hostPort}` : '',
        proxyEnabled: next,
      });
      // 只回填代理字段，避免覆盖用户尚未保存的 FlareSolverr 输入
      applyProxy(saved);
      setMsg(saved.configured ? '已启用代理' : '已关闭代理');
    });
  }

  async function onToggleFlare(next: boolean) {
    if (!isAdmin) return;
    const addr = parseAddr(flareAddr, FLARE_SCHEMES, 'http');
    if (!addr.ok) {
      setMsg(FLARE_ADDR_ERROR);
      return;
    }
    if (next && !addr.hostPort) {
      setMsg('请先填写 FlareSolverr 主机和端口');
      return;
    }
    await run('保存失败', async () => {
      const saved = await putNetwork({
        flareSolverrUrl: addr.hostPort ? addr.url : '',
        flareSolverrEnabled: next,
      });
      // 只回填过盾字段，避免覆盖用户尚未保存的代理输入
      applyFlare(saved);
      setMsg(saved.flareSolverrConfigured ? '已启用过盾' : '已关闭过盾');
    });
  }

  async function onTest() {
    if (!isAdmin) return;
    const addr = parseAddr(proxyAddr, PROXY_SCHEMES, proxyScheme);
    if (!addr.ok) {
      setMsg(PROXY_ADDR_ERROR);
      return;
    }
    const scheme = addr.hostPort ? addr.scheme : proxyScheme;
    await run('代理测试失败', async () => {
      const r = await testNetwork({
        proxyUrl: addr.hostPort ? `${scheme}://${addr.hostPort}` : '',
      });
      setMsg(testResultText(r, '代理正常', '代理失败'));
    });
  }

  async function onTestFlare() {
    if (!isAdmin) return;
    const addr = parseAddr(flareAddr, FLARE_SCHEMES, 'http');
    if (!addr.ok) {
      setMsg(FLARE_ADDR_ERROR);
      return;
    }
    await run('FlareSolverr 测试失败', async () => {
      const r = await testFlareSolverr({
        flareSolverrUrl: addr.hostPort ? addr.url : '',
      });
      setMsg(testResultText(r, 'FlareSolverr 正常', 'FlareSolverr 失败'));
    });
  }

  async function onSave() {
    if (!isAdmin) return;
    const proxy = parseAddr(proxyAddr, PROXY_SCHEMES, proxyScheme);
    const flare = parseAddr(flareAddr, FLARE_SCHEMES, 'http');
    if (!proxy.ok) {
      setMsg(PROXY_ADDR_ERROR);
      return;
    }
    if (!flare.ok) {
      setMsg(FLARE_ADDR_ERROR);
      return;
    }
    const proxySchemeFinal = proxy.hostPort ? proxy.scheme : proxyScheme;
    setProxyScheme(proxySchemeFinal);
    await run('保存失败', async () => {
      const saved = await putNetwork({
        proxyUrl: proxy.hostPort ? `${proxySchemeFinal}://${proxy.hostPort}` : '',
        proxyEnabled: Boolean(proxy.hostPort) && enabled,
        flareSolverrUrl: flare.hostPort ? flare.url : '',
        flareSolverrEnabled: Boolean(flare.hostPort) && flareEnabled,
      });
      applyPublic(saved);
      const bits: string[] = [];
      if (saved.configured) bits.push('代理已启用');
      else if (proxy.hostPort) bits.push('代理已保存未启用');
      if (saved.flareSolverrConfigured) bits.push('过盾已启用');
      else if (flare.hostPort) bits.push('过盾已保存未启用');
      setMsg(bits.length ? bits.join('，') : '已清空');
    });
  }

  async function onSaveGithub() {
    if (!isAdmin) return;
    await run('保存失败', async () => {
      const next = await putNetwork({
        githubApiUrl: ghApi.trim() || 'https://api.github.com',
        githubToken: ghToken.trim(),
        githubMirror: ghMirror,
      });
      applyGithub(next);
      setMsg('GitHub 配置已保存');
    });
  }

  const active = enabled && Boolean(proxyAddr.trim());
  const flareActive = flareEnabled && Boolean(flareAddr.trim());
  const locked = busy || loading || !isAdmin;

  return (
    <AppPush title="网络代理" onBack={onBack}>
      <div className="network-panel">
        <ul className="settings-group">
          <li>
            <div className="settings-kv">
              <span className="settings-kv__key">状态</span>
              <span
                className={cn(
                  'settings-nav__status',
                  active || flareActive
                    ? 'settings-nav__status--ok'
                    : 'settings-nav__status--warn',
                )}
              >
                {loading
                  ? '…'
                  : active && flareActive
                    ? '代理与 Flare'
                    : active
                      ? '代理已启用'
                      : flareActive
                        ? 'Flare 已启用'
                        : '未启用'}
              </span>
            </div>
          </li>
        </ul>

        <p className="settings-group-label">网络代理</p>
        <ul className="settings-group">
          <li>
            <div className="settings-kv">
              <span className="settings-kv__key">启用代理</span>
              <Switch
                checked={enabled}
                onCheckedChange={(v) => void onToggle(Boolean(v))}
                disabled={locked}
              />
            </div>
          </li>
          <li>
            <div className="settings-kv">
              <span className="settings-kv__key">协议</span>
              <select
                className="settings-kv__input allow-select"
                value={proxyScheme}
                onChange={(e) => setProxyScheme(e.target.value)}
                disabled={locked}
                aria-label="代理协议"
              >
                {PROXY_SCHEMES.map((s) => (
                  <option key={s} value={s}>
                    {s}
                  </option>
                ))}
              </select>
            </div>
          </li>
          <li>
            <div className="settings-kv">
              <span className="settings-kv__key">地址</span>
              <input
                type="text"
                className="settings-kv__input allow-select"
                placeholder="127.0.0.1:7890"
                value={proxyAddr}
                onChange={(e) => setProxyAddr(e.target.value)}
                autoCapitalize="off"
                autoCorrect="off"
                autoComplete="off"
                spellCheck={false}
                disabled={locked}
              />
            </div>
          </li>
        </ul>
        <div className="app-actions">
          <button
            type="button"
            className="app-btn-secondary"
            disabled={locked}
            onClick={() => void onTest()}
          >
            测试代理
          </button>
        </div>

        <p className="settings-group-label settings-group-label--spaced">
          FlareSolverr
        </p>
        <ul className="settings-group">
          <li>
            <div className="settings-kv">
              <span className="settings-kv__key">启用过盾</span>
              <Switch
                checked={flareEnabled}
                onCheckedChange={(v) => void onToggleFlare(Boolean(v))}
                disabled={locked}
              />
            </div>
          </li>
          <li>
            <div className="settings-kv">
              <span className="settings-kv__key">地址</span>
              <input
                type="text"
                className="settings-kv__input allow-select"
                placeholder="127.0.0.1:8191"
                value={flareAddr}
                onChange={(e) => setFlareAddr(e.target.value.trim())}
                autoCapitalize="off"
                autoCorrect="off"
                autoComplete="off"
                spellCheck={false}
                disabled={locked}
              />
            </div>
          </li>
        </ul>
        <div className="app-actions">
          <button
            type="button"
            className="app-btn-secondary"
            disabled={locked}
            onClick={() => void onTestFlare()}
          >
            测试 Flare
          </button>
          <button
            type="button"
            className="app-btn-primary"
            disabled={locked}
            onClick={() => void onSave()}
          >
            保存
          </button>
        </div>

        <p className="settings-group-label settings-group-label--spaced network-proxy-label">
          <span>GitHub API</span>
          <a
            className="settings-text-link"
            href="https://github.com/settings/tokens"
            target="_blank"
            rel="noreferrer noopener"
          >
            获取 Token
          </a>
        </p>
        <section className="app-section network-proxy-card">
          <div className="app-section-body">
            <label className="app-field">
              <span className="app-label">API 地址</span>
              <input
                type="text"
                className="allow-select"
                placeholder="https://api.github.com"
                value={ghApi}
                onChange={(e) => setGhApi(e.target.value.trim())}
                autoCapitalize="off"
                autoCorrect="off"
                autoComplete="off"
                spellCheck={false}
                disabled={locked}
              />
            </label>
            <label className="app-field">
              <span className="app-label">Token</span>
              <input
                type="password"
                className="allow-select"
                placeholder={ghTokenSet ? '已配置，留空不修改' : '可选，留空即匿名访问'}
                value={ghToken}
                onChange={(e) => setGhToken(e.target.value)}
                autoCapitalize="off"
                autoCorrect="off"
                autoComplete="off"
                spellCheck={false}
                disabled={locked}
              />
            </label>
          </div>
        </section>

        <p className="settings-group-label settings-group-label--spaced">
          GitHub 加速镜像
        </p>
        <section className="app-section network-proxy-card">
          <div className="app-section-body">
            <label className="app-field">
              <span className="app-label">镜像</span>
              <select
                className="allow-select"
                value={ghMirror}
                onChange={(e) => setGhMirror(e.target.value)}
                disabled={locked}
              >
                {(ghPresets.length
                  ? ghPresets
                  : [{ url: '', label: '不使用镜像（直连 GitHub）' }]
                ).map((p) => (
                  <option key={p.url} value={p.url}>
                    {p.label}
                  </option>
                ))}
              </select>
            </label>
          </div>
        </section>
        <div className="app-actions">
          <button
            type="button"
            className="app-btn-primary"
            disabled={locked}
            onClick={() => void onSaveGithub()}
          >
            保存 GitHub 配置
          </button>
        </div>

        <AppMsg allowSelect onDismiss={() => setMsg('')}>
          {msg}
        </AppMsg>
      </div>
    </AppPush>
  );
}
