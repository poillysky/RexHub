import { useEffect, useState } from 'react';
import {
  getP2PSearchSettings,
  putP2PSearchSettings,
  testP2PSearch,
} from '@/lib/api';
import { Switch } from '@/components/ui/switch';
import { useAuth } from '@/providers/AuthProvider';
import { cn } from '@/lib/utils';
import { testResultText, usePanelAction } from '@/hooks/usePanelAction';
import { ConnectionPanelShell } from './connection/ConnectionPanelShell';

export function P2PSearchPanel({ onBack }: { onBack: () => void }) {
  const { isAdmin } = useAuth();
  const [enabled, setEnabled] = useState(true);
  const [baseUrl, setBaseUrl] = useState('');
  const [apiKey, setApiKey] = useState('');
  const [hasApiKey, setHasApiKey] = useState(false);
  const [timeoutSec, setTimeoutSec] = useState('30');
  const [loading, setLoading] = useState(true);
  const { msg, setMsg, busy, run } = usePanelAction();
  const locked = loading || busy || !isAdmin;

  useEffect(() => {
    let alive = true;
    void (async () => {
      try {
        const d = await getP2PSearchSettings();
        if (!alive) return;
        setEnabled(d.enabled !== false);
        setBaseUrl(d.baseUrl || '');
        setHasApiKey(Boolean(d.hasApiKey));
        setTimeoutSec(String(d.timeoutSec ?? 30));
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
  const configured = enabled && Boolean(base);

  function parseTimeout(): number | null {
    const n = Number(timeoutSec);
    return Number.isFinite(n) && n >= 5 && n <= 120 ? n : null;
  }

  async function onTest() {
    if (!base) {
      setMsg('请填写服务地址');
      return;
    }
    const seconds = parseTimeout();
    if (seconds === null) {
      setMsg('超时需在 5-120 秒之间');
      return;
    }
    await run('测试失败', async () => {
      const r = await testP2PSearch({ baseUrl: base, apiKey, timeoutSec: seconds });
      setMsg(testResultText(r, '连接成功', '连接失败'));
    });
  }

  async function onSave() {
    if (!base) {
      setMsg('请填写服务地址');
      return;
    }
    const seconds = parseTimeout();
    if (seconds === null) {
      setMsg('超时需在 5-120 秒之间');
      return;
    }
    await run('保存失败', async () => {
      const next = await putP2PSearchSettings({
        enabled,
        baseUrl: base,
        apiKey,
        timeoutSec: seconds,
      });
      setEnabled(next.enabled !== false);
      setBaseUrl(next.baseUrl || base);
      setHasApiKey(Boolean(next.hasApiKey));
      setApiKey('');
      setTimeoutSec(String(next.timeoutSec ?? 30));
      setMsg('已保存');
    });
  }

  return (
    <ConnectionPanelShell
      title="P2P Search"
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
                <img src="/brand/p2psearch.svg" alt="" width={26} height={26} decoding="async" />
              </span>
              <span className="settings-nav__main">
                <span className="settings-nav__title">启用 P2P Search</span>
                <span className="settings-nav__desc">ED2K 资源搜索</span>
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
                placeholder="http://192.168.2.38:8088"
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
              <span className="app-label">API 密钥</span>
              <input
                className="allow-select"
                placeholder={hasApiKey ? '已保存，留空不改' : 'p2p_...'}
                value={apiKey}
                onChange={(e) => setApiKey(e.target.value)}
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
                placeholder="30"
                value={timeoutSec}
                onChange={(e) => setTimeoutSec(e.target.value)}
                disabled={locked}
              />
            </label>
          </div>
        </section>
      </div>
    </ConnectionPanelShell>
  );
}
