'use client';

import { useCallback, useEffect, useState } from 'react';
import {
  BookOpen,
  Check,
  ChevronRight,
  CodeXml,
  Copy,
  KeyRound,
  LogOut,
  Users,
  Webhook,
} from 'lucide-react';
import { useAuth } from '@/providers/AuthProvider';
import {
  adminCreateUser,
  adminDeleteUser,
  adminResetUserPassword,
  adminRevokeUserSessions,
  adminSetUserRole,
  authChangePassword,
  createApiToken,
  getMcpGuide,
  listApiTokens,
  listUsers,
  revokeApiToken,
  type ApiToken,
  type ApiTokenCreated,
  type McpToolGuide,
} from '@/lib/api';
import { copyText } from '@/lib/clipboard';
import type { AuthUser } from '@/types/resource';
import { AppPush } from '@/components/ui/AppPush';
import { AppFootnote, AppMsg } from '@/components/ui/AppMsg';
import { cn } from '@/lib/utils';

type Sub =
  | null
  | 'password'
  | 'users'
  | 'create'
  | 'api'
  | 'mcp'
  | 'mcp-guide'
  | { kind: 'detail'; user: AuthUser };

function toolSkillText(t: McpToolGuide): string {
  const params = t.params
    .map((p) => {
      const bits = [p.type, p.required ? '必填' : '可选'];
      if (p.enum.length) bits.push(`可选值：${p.enum.join(' / ')}`);
      else if (p.default !== undefined && p.default !== null) bits.push(`默认：${String(p.default)}`);
      return `- ${p.name}（${bits.join('，')}）`;
    })
    .join('\n');
  return [
    `# MCP 工具 Skill：${t.name}（${t.category}）`,
    '',
    t.description,
    '',
    '## 参数',
    params || '- 无',
    '',
    '## 操作指南',
    t.skill || t.description,
    '',
    '## 示例',
    t.example,
  ].join('\n');
}

/** 后端校验：8–128 个字符，且 bcrypt 只取前 72 字节 */
const PASSWORD_MAX_BYTES = 72;
const PASSWORD_HINT = '密码 8–128 位，最多 72 字节（中文约 24 个字符）';

function passwordError(pwd: string): string | null {
  const chars = Array.from(pwd).length;
  if (chars < 8 || chars > 128) return '密码须为 8–128 位';
  if (new TextEncoder().encode(pwd).length > PASSWORD_MAX_BYTES) {
    return '密码过长：最多 72 字节（中文约 24 个字符）';
  }
  return null;
}

/** 元库时间统一按 UTC 存储，界面按本地时区展示 */
function formatTime(raw?: string): string {
  if (!raw) return '';
  const d = new Date(`${raw.replace(' ', 'T')}Z`);
  if (Number.isNaN(d.getTime())) return raw;
  return d.toLocaleString('zh-CN', {
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  });
}

export function UserManagePanel({
  onBack,
  onLogout,
}: {
  onBack: () => void;
  onLogout: () => void;
}) {
  const { user, isAdmin } = useAuth();
  const [sub, setSub] = useState<Sub>(null);
  const [panelMsg, setPanelMsg] = useState('');
  const [busy, setBusy] = useState(false);

  const [users, setUsers] = useState<AuthUser[]>([]);
  const [listMsg, setListMsg] = useState('');
  const [listLoading, setListLoading] = useState(false);

  const [currentPwd, setCurrentPwd] = useState('');
  const [nextPwd, setNextPwd] = useState('');
  const [confirmPwd, setConfirmPwd] = useState('');
  const [pwdMsg, setPwdMsg] = useState('');

  const [newName, setNewName] = useState('');
  const [newPwd, setNewPwd] = useState('');
  const [newAdmin, setNewAdmin] = useState(false);
  const [createMsg, setCreateMsg] = useState('');

  const [resetPwd, setResetPwd] = useState('');
  const [detailMsg, setDetailMsg] = useState('');
  const [deleteConfirm, setDeleteConfirm] = useState('');

  const [apiTokens, setApiTokens] = useState<ApiToken[]>([]);
  const [apiLoading, setApiLoading] = useState(false);
  const [apiName, setApiName] = useState('');
  const [apiScope, setApiScope] = useState<'read' | 'full'>('read');
  const [apiCreated, setApiCreated] = useState<ApiTokenCreated | null>(null);
  const [apiCopied, setApiCopied] = useState(false);
  const [apiMsg, setApiMsg] = useState('');

  const [mcpEndpoint, setMcpEndpoint] = useState('/api/mcp');
  const [mcpTools, setMcpTools] = useState<McpToolGuide[]>([]);
  const [mcpLoading, setMcpLoading] = useState(false);
  const [mcpMsg, setMcpMsg] = useState('');

  const initial = (user?.username || '?').slice(0, 1).toUpperCase();
  const selfId = user?.id;

  const refreshUsers = useCallback(async () => {
    if (!isAdmin) return;
    setListLoading(true);
    setListMsg('');
    try {
      setUsers(await listUsers());
    } catch (e) {
      setListMsg(e instanceof Error ? e.message : '加载失败');
    } finally {
      setListLoading(false);
    }
  }, [isAdmin]);

  useEffect(() => {
    if (sub === 'users') void refreshUsers();
  }, [sub, refreshUsers]);

  const refreshApiTokens = useCallback(async () => {
    setApiLoading(true);
    try {
      setApiTokens(await listApiTokens());
    } catch (e) {
      setApiMsg(e instanceof Error ? e.message : '加载失败');
    } finally {
      setApiLoading(false);
    }
  }, []);

  useEffect(() => {
    if (sub === 'api') void refreshApiTokens();
  }, [sub, refreshApiTokens]);

  useEffect(() => {
    if (sub === 'mcp') {
      setMcpEndpoint(`${window.location.origin}/api/mcp`);
      return;
    }
    if (sub !== 'mcp-guide' || mcpTools.length > 0) return;
    setMcpLoading(true);
    getMcpGuide()
      .then(setMcpTools)
      .catch((e) => setMcpMsg(e instanceof Error ? e.message : '加载失败'))
      .finally(() => setMcpLoading(false));
  }, [sub, mcpTools.length]);

  async function onCopyValue(text: string, okMsg: string) {
    const ok = await copyText(text);
    setMcpMsg(ok ? okMsg : '复制失败，请长按选择手动复制');
  }

  async function onCreateApiToken() {
    const name = apiName.trim();
    if (!name) {
      setApiMsg('请填写令牌名称');
      return;
    }
    setBusy(true);
    setApiMsg('');
    try {
      const created = await createApiToken(name, apiScope);
      setApiCreated(created);
      setApiCopied(false);
      setApiName('');
      setApiScope('read');
      await refreshApiTokens();
    } catch (e) {
      setApiMsg(e instanceof Error ? e.message : '生成失败');
    } finally {
      setBusy(false);
    }
  }

  async function onCopyApiToken() {
    if (!apiCreated) return;
    const ok = await copyText(apiCreated.token);
    setApiCopied(ok);
    if (!ok) setApiMsg('复制失败，请长按选择手动复制');
  }

  async function onRevokeApiToken(target: ApiToken) {
    if (!window.confirm(`撤销令牌「${target.name}」？使用该 Key 的服务将立即失效。`)) return;
    setBusy(true);
    setApiMsg('');
    try {
      await revokeApiToken(target.id);
      if (apiCreated?.id === target.id) setApiCreated(null);
      await refreshApiTokens();
      setApiMsg(`已撤销令牌「${target.name}」`);
    } catch (e) {
      setApiMsg(e instanceof Error ? e.message : '撤销失败');
    } finally {
      setBusy(false);
    }
  }

  async function onChangePassword() {
    const err = passwordError(nextPwd);
    setPwdMsg(err ?? '');
    if (err) return;
    if (nextPwd !== confirmPwd) {
      setPwdMsg('两次输入不一致');
      return;
    }
    setBusy(true);
    try {
      await authChangePassword(currentPwd, nextPwd);
      setCurrentPwd('');
      setNextPwd('');
      setConfirmPwd('');
      setPwdMsg('');
      setSub(null);
      setPanelMsg('密码已更新');
    } catch (e) {
      setPwdMsg(e instanceof Error ? e.message : '修改失败');
    } finally {
      setBusy(false);
    }
  }

  async function onCreate() {
    setCreateMsg('');
    if (!newName.trim()) {
      setCreateMsg('请填写用户名');
      return;
    }
    const err = passwordError(newPwd);
    if (err) {
      setCreateMsg(err);
      return;
    }
    setBusy(true);
    try {
      await adminCreateUser(newName.trim(), newPwd, newAdmin);
      const created = newName.trim();
      setNewName('');
      setNewPwd('');
      setNewAdmin(false);
      setSub('users');
      setPanelMsg(`已创建用户「${created}」`);
    } catch (e) {
      setCreateMsg(e instanceof Error ? e.message : '创建失败');
    } finally {
      setBusy(false);
    }
  }

  async function onReset(target: AuthUser) {
    const err = passwordError(resetPwd);
    setDetailMsg(err ?? '');
    if (err) return;
    if (!window.confirm(`重置后「${target.username}」所有会话将被强制下线，确定继续？`)) return;
    setBusy(true);
    try {
      await adminResetUserPassword(target.id, resetPwd);
      setResetPwd('');
      setDeleteConfirm('');
      setSub('users');
      setPanelMsg(`已重置「${target.username}」的密码，其会话已全部下线`);
    } catch (e) {
      setDetailMsg(e instanceof Error ? e.message : '重置失败');
    } finally {
      setBusy(false);
    }
  }

  async function onToggleRole(target: AuthUser) {
    const nextAdmin = !target.is_admin;
    const label = nextAdmin
      ? `将「${target.username}」设为管理员？`
      : `取消「${target.username}」的管理员权限？`;
    if (!window.confirm(label)) return;
    setBusy(true);
    setDetailMsg('');
    try {
      await adminSetUserRole(target.id, nextAdmin);
      setDeleteConfirm('');
      setSub('users');
      setPanelMsg(nextAdmin ? '已设为管理员' : '已取消管理员权限');
    } catch (e) {
      setDetailMsg(e instanceof Error ? e.message : '角色更新失败');
    } finally {
      setBusy(false);
    }
  }

  async function onRevokeSessions(target: AuthUser) {
    if (!window.confirm(`强制「${target.username}」下线？`)) return;
    setBusy(true);
    setDetailMsg('');
    try {
      const revoked = await adminRevokeUserSessions(target.id);
      setDeleteConfirm('');
      setSub('users');
      setPanelMsg(`已下线 ${revoked} 个会话`);
    } catch (e) {
      setDetailMsg(e instanceof Error ? e.message : '下线失败');
    } finally {
      setBusy(false);
    }
  }

  async function onDelete(target: AuthUser) {
    if (deleteConfirm !== target.username) return;
    if (!window.confirm(`确定永久删除用户「${target.username}」？`)) return;
    setBusy(true);
    setDetailMsg('');
    try {
      await adminDeleteUser(target.id);
      setDeleteConfirm('');
      setSub('users');
      setPanelMsg(`已删除用户「${target.username}」`);
    } catch (e) {
      setDetailMsg(e instanceof Error ? e.message : '删除失败');
    } finally {
      setBusy(false);
    }
  }

  function onLogoutClick() {
    if (!window.confirm('确定退出登录？')) return;
    onLogout();
  }

  const mcpConfig = [
    '- insert:',
    '    - id: mcp-rexhub',
    "      name: '@deepseek-ai/dsh-mcp-client'",
    '      config:',
    '        serverName: rexhub',
    '        transport: streamable-http',
    `        url: ${mcpEndpoint}`,
    '        headers:',
    '          Authorization: Bearer <API Key>',
    '        toolLoading: on-demand',
    '        toolCallTimeoutMs: 90000',
  ].join('\n');
  const mcpCategories = Array.from(new Set(mcpTools.map((t) => t.category)));

  return (
    <>
      <AppPush title="权限管理" scrollKey="users-hub" onBack={onBack}>
        <div className="user-card">
          <span className="user-card__avatar" aria-hidden>
            {initial}
          </span>
          <div className="user-card__main">
            <div className="user-card__name">{user?.username || '未登录'}</div>
            <div className="user-card__meta">
              <span className={cn('user-card__badge', !isAdmin && 'user-card__badge--mute')}>
                {isAdmin ? '管理员' : '普通用户'}
              </span>
              {user?.created_at ? (
                <span className="user-card__date">加入 {formatTime(user.created_at)}</span>
              ) : null}
            </div>
          </div>
        </div>

        <p className="settings-group-label">账号</p>
        <ul className="settings-group">
          <li>
            <div className="settings-kv">
              <span className="settings-kv__key">用户名</span>
              <span className="settings-kv__val">{user?.username || '—'}</span>
            </div>
          </li>
          <li>
            <div className="settings-kv">
              <span className="settings-kv__key">角色</span>
              <span className="settings-kv__val">{isAdmin ? '管理员' : '普通用户'}</span>
            </div>
          </li>
        </ul>

        {isAdmin ? (
          <>
            <p className="settings-group-label">权限管理</p>
            <ul className="settings-group">
              <li>
                <button type="button" className="settings-nav" onClick={() => setSub('users')}>
                  <span className="settings-nav__icon settings-nav__icon--blue" aria-hidden>
                    <Users size={14} strokeWidth={2.25} />
                  </span>
                  <span className="settings-nav__main">
                    <span className="settings-nav__title">权限管理</span>
                    <span className="settings-nav__desc">
                      查看、创建、角色、重置密码、下线、删除
                    </span>
                  </span>
                  <ChevronRight className="settings-nav__chev" size={16} strokeWidth={2.25} />
                </button>
              </li>
            </ul>
          </>
        ) : null}

        <p className="settings-group-label">安全</p>
        <ul className="settings-group">
          <li>
            <button type="button" className="settings-nav" onClick={() => setSub('password')}>
              <span className="settings-nav__icon settings-nav__icon--indigo" aria-hidden>
                <KeyRound size={14} strokeWidth={2.25} />
              </span>
              <span className="settings-nav__main">
                <span className="settings-nav__title">修改密码</span>
                <span className="settings-nav__desc">定期更换更安全</span>
              </span>
              <ChevronRight className="settings-nav__chev" size={16} strokeWidth={2.25} />
            </button>
          </li>
        </ul>

        <p className="settings-group-label">API</p>
        <ul className="settings-group">
          <li>
            <button
              type="button"
              className="settings-nav"
              onClick={() => {
                setApiCreated(null);
                setApiCopied(false);
                setApiMsg('');
                setSub('api');
              }}
            >
              <span className="settings-nav__icon settings-nav__icon--teal" aria-hidden>
                <CodeXml size={14} strokeWidth={2.25} />
              </span>
              <span className="settings-nav__main">
                <span className="settings-nav__title">API 生成</span>
                <span className="settings-nav__desc">生成 API Key，其他服务可直接调用</span>
              </span>
              <ChevronRight className="settings-nav__chev" size={16} strokeWidth={2.25} />
            </button>
          </li>
          <li>
            <button
              type="button"
              className="settings-nav"
              onClick={() => {
                setMcpMsg('');
                setSub('mcp');
              }}
            >
              <span className="settings-nav__icon settings-nav__icon--blue" aria-hidden>
                <Webhook size={14} strokeWidth={2.25} />
              </span>
              <span className="settings-nav__main">
                <span className="settings-nav__title">MCP 服务</span>
                <span className="settings-nav__desc">接入地址与客户端配置</span>
              </span>
              <ChevronRight className="settings-nav__chev" size={16} strokeWidth={2.25} />
            </button>
          </li>
          <li>
            <button
              type="button"
              className="settings-nav"
              onClick={() => {
                setMcpMsg('');
                setSub('mcp-guide');
              }}
            >
              <span className="settings-nav__icon settings-nav__icon--orange" aria-hidden>
                <BookOpen size={14} strokeWidth={2.25} />
              </span>
              <span className="settings-nav__main">
                <span className="settings-nav__title">工具 Skill 指南</span>
                <span className="settings-nav__desc">各工具参数与操作说明</span>
              </span>
              <ChevronRight className="settings-nav__chev" size={16} strokeWidth={2.25} />
            </button>
          </li>
        </ul>

        <ul className="settings-group">
          <li>
            <button
              type="button"
              className="settings-nav settings-nav--danger"
              onClick={onLogoutClick}
            >
              <span className="settings-nav__icon settings-nav__icon--danger" aria-hidden>
                <LogOut size={14} strokeWidth={2.25} />
              </span>
              <span className="settings-nav__main">
                <span className="settings-nav__title">退出登录</span>
              </span>
            </button>
          </li>
        </ul>
        <AppMsg onDismiss={() => setPanelMsg('')}>{panelMsg}</AppMsg>
      </AppPush>

      {sub === 'api' ? (
        <AppPush
          title="API 生成"
          scrollKey="users-api"
          onBack={() => {
            setSub(null);
            setApiCreated(null);
            setApiCopied(false);
            setApiMsg('');
          }}
        >
          {apiCreated ? (
            <>
              <p className="settings-group-label">已生成（仅显示一次）</p>
              <section className="app-section api-token-created">
                <div className="app-section-body">
                  <div className="app-field app-field--stack">
                    <span className="app-label">{apiCreated.name}</span>
                    <code className="api-token-code allow-select">{apiCreated.token}</code>
                  </div>
                </div>
              </section>
              <div className="app-actions">
                <button
                  type="button"
                  className="app-btn-primary app-btn-block api-token-copy"
                  onClick={() => void onCopyApiToken()}
                >
                  {apiCopied ? (
                    <>
                      <Check size={16} strokeWidth={2.25} aria-hidden /> 已复制
                    </>
                  ) : (
                    <>
                      <Copy size={16} strokeWidth={2.25} aria-hidden /> 复制 API Key
                    </>
                  )}
                </button>
              </div>
              <AppFootnote>
                仅显示一次，请妥善保存。请求头使用 Authorization: Bearer {'<API Key>'}
              </AppFootnote>
              <div className="app-actions">
                <button
                  type="button"
                  className="app-btn-secondary app-btn-block"
                  onClick={() => setApiCreated(null)}
                >
                  我已保存
                </button>
              </div>
            </>
          ) : (
            <>
              <p className="settings-group-label">生成 API Key</p>
              <section className="app-section api-token-form">
                <div className="app-section-body">
                  <label className="app-field">
                    <span className="app-label">名称</span>
                    <input
                      autoComplete="off"
                      placeholder="例如：drama-hub"
                      maxLength={40}
                      value={apiName}
                      onChange={(e) => setApiName(e.target.value)}
                    />
                  </label>
                  <label className="app-field">
                    <span className="app-label">权限</span>
                    <select
                      className="allow-select"
                      value={apiScope}
                      onChange={(e) =>
                        setApiScope(e.target.value === 'full' ? 'full' : 'read')
                      }
                    >
                      <option value="read">只读（GET 与 MCP）</option>
                      <option value="full">完整权限（等同账号）</option>
                    </select>
                  </label>
                </div>
              </section>
              <AppFootnote>
                令牌默认 90 天过期；修改密码或管理员重置密码会吊销该用户全部 API 令牌。
              </AppFootnote>
              <div className="app-actions">
                <button
                  type="button"
                  className="app-btn-primary app-btn-block"
                  disabled={busy}
                  onClick={() => void onCreateApiToken()}
                >
                  生成
                </button>
              </div>
            </>
          )}

          <p className="settings-group-label">
            已生成的令牌{apiTokens.length > 0 ? `（${apiTokens.length}）` : ''}
          </p>
          {apiLoading ? (
            <p className="app-loading">加载中…</p>
          ) : apiTokens.length === 0 ? (
            <div className="api-token-empty">
              <span className="api-token-empty__icon" aria-hidden>
                <CodeXml size={22} strokeWidth={1.8} />
              </span>
              <span className="api-token-empty__title">暂无 API 令牌</span>
              <span className="api-token-empty__desc">在上方填写名称生成后，会显示在这里</span>
            </div>
          ) : (
            <ul className="settings-group">
              {apiTokens.map((t) => (
                <li key={t.id}>
                  <div className="api-token-row">
                    <span className="api-token-row__icon" aria-hidden>
                      <KeyRound size={14} strokeWidth={2.25} />
                    </span>
                    <div className="api-token-row__main">
                      <span className="api-token-row__name">{t.name}</span>
                      <span className="api-token-row__meta">
                        {t.prefix}… · {t.scope === 'full' ? '完整权限' : '只读'}
                        {t.expires_at ? ` · 有效期至 ${formatTime(t.expires_at)}` : ''} ·{' '}
                        {t.last_used_at ? `最近使用 ${formatTime(t.last_used_at)}` : '尚未使用'}
                      </span>
                    </div>
                    <button
                      type="button"
                      className="api-token-revoke"
                      disabled={busy}
                      onClick={() => void onRevokeApiToken(t)}
                    >
                      撤销
                    </button>
                  </div>
                </li>
              ))}
            </ul>
          )}
          <AppMsg onDismiss={() => setApiMsg('')}>{apiMsg}</AppMsg>
        </AppPush>
      ) : null}

      {sub === 'mcp' ? (
        <AppPush
          title="MCP 服务"
          scrollKey="users-mcp"
          onBack={() => {
            setSub(null);
            setMcpMsg('');
          }}
        >
          <p className="settings-group-label">接入信息</p>
          <ul className="settings-group">
            <li>
              <div className="settings-kv">
                <span className="settings-kv__key">端点</span>
                <span className="settings-kv__val allow-select">{mcpEndpoint}</span>
              </div>
            </li>
            <li>
              <div className="settings-kv">
                <span className="settings-kv__key">传输</span>
                <span className="settings-kv__val">Streamable HTTP</span>
              </div>
            </li>
            <li>
              <div className="settings-kv">
                <span className="settings-kv__key">鉴权</span>
                <span className="settings-kv__val">Authorization: Bearer API Key</span>
              </div>
            </li>
          </ul>
          <div className="app-actions">
            <button
              type="button"
              className="app-btn-secondary app-btn-block api-token-copy"
              onClick={() => void onCopyValue(mcpEndpoint, '已复制 MCP 端点')}
            >
              <Copy size={16} strokeWidth={2.25} aria-hidden /> 复制端点
            </button>
            <button
              type="button"
              className="app-btn-secondary app-btn-block"
              onClick={() => {
                setApiCreated(null);
                setApiCopied(false);
                setApiMsg('');
                setSub('api');
              }}
            >
              生成 API Key
            </button>
          </div>

          <p className="settings-group-label">客户端配置</p>
          <pre className="mcp-config-code allow-select">{mcpConfig}</pre>
          <div className="app-actions">
            <button
              type="button"
              className="app-btn-primary app-btn-block api-token-copy"
              onClick={() => void onCopyValue(mcpConfig, '已复制客户端配置')}
            >
              <Copy size={16} strokeWidth={2.25} aria-hidden /> 复制配置
            </button>
          </div>
          <AppMsg onDismiss={() => setMcpMsg('')}>{mcpMsg}</AppMsg>
        </AppPush>
      ) : null}

      {sub === 'mcp-guide' ? (
        <AppPush
          title="工具 Skill 指南"
          scrollKey="users-mcp-guide"
          onBack={() => {
            setSub(null);
            setMcpMsg('');
          }}
        >
          {mcpLoading ? (
            <p className="app-loading">加载中…</p>
          ) : mcpTools.length === 0 ? (
            <div className="api-token-empty">
              <span className="api-token-empty__icon" aria-hidden>
                <BookOpen size={22} strokeWidth={1.8} />
              </span>
              <span className="api-token-empty__title">暂无工具指南</span>
              <span className="api-token-empty__desc">MCP 工具清单加载后会显示在这里</span>
            </div>
          ) : (
            <>
              <p className="settings-group-label">全部工具 {mcpTools.length} 个（只读）</p>
              {mcpCategories.map((cat) => (
                <div key={cat} className="mcp-tool-group">
                  <p className="settings-group-label">{cat}</p>
                  <div className="mcp-tool-list">
                    {mcpTools
                      .filter((t) => t.category === cat)
                      .map((t) => (
                        <article key={t.name} className="mcp-tool-card">
                          <header className="mcp-tool-card__head">
                            <code className="mcp-tool-card__name">{t.name}</code>
                            <button
                              type="button"
                              className="mcp-tool-card__copy"
                              onClick={() =>
                                void onCopyValue(toolSkillText(t), `已复制 ${t.name} 的 Skill`)
                              }
                            >
                              复制 Skill
                            </button>
                          </header>
                          <p className="mcp-tool-card__desc">{t.description}</p>
                          {t.params.length > 0 ? (
                            <ul className="mcp-tool-card__params">
                              {t.params.map((p) => (
                                <li key={p.name}>
                                  <code>{p.name}</code>
                                  <span>
                                    {p.required ? '必填' : '可选'}
                                    {p.enum.length
                                      ? `（可选值：${p.enum.join(' / ')}）`
                                      : p.default !== undefined && p.default !== null
                                        ? `（默认 ${String(p.default)}）`
                                        : `（${p.type}）`}
                                  </span>
                                </li>
                              ))}
                            </ul>
                          ) : null}
                          {t.skill ? (
                            <div className="mcp-tool-card__skill">
                              {t.skill.split('\n').map((line, i) => (
                                <p key={i}>{line}</p>
                              ))}
                            </div>
                          ) : null}
                          {t.example ? (
                            <pre className="mcp-tool-card__example allow-select">
                              <code>{t.example}</code>
                            </pre>
                          ) : null}
                        </article>
                      ))}
                  </div>
                </div>
              ))}
            </>
          )}
          <AppMsg onDismiss={() => setMcpMsg('')}>{mcpMsg}</AppMsg>
        </AppPush>
      ) : null}

      {sub === 'password' ? (
        <AppPush
          title="修改密码"
          scrollKey="users-password"
          onBack={() => setSub(null)}
        >
          <section className="app-section">
            <div className="app-section-body">
              <label className="app-field">
                <span className="app-label">当前</span>
                <input
                  type="password"
                  autoComplete="current-password"
                  placeholder="当前密码"
                  value={currentPwd}
                  onChange={(e) => setCurrentPwd(e.target.value)}
                />
              </label>
              <label className="app-field">
                <span className="app-label">新密码</span>
                <input
                  type="password"
                  autoComplete="new-password"
                  placeholder="至少 8 位"
                  maxLength={128}
                  value={nextPwd}
                  onChange={(e) => setNextPwd(e.target.value)}
                />
              </label>
              <label className="app-field">
                <span className="app-label">确认</span>
                <input
                  type="password"
                  autoComplete="new-password"
                  placeholder="再输入一次"
                  maxLength={128}
                  value={confirmPwd}
                  onChange={(e) => setConfirmPwd(e.target.value)}
                />
              </label>
            </div>
          </section>
          <AppFootnote>{PASSWORD_HINT}</AppFootnote>
          <div className="app-actions">
            <button
              type="button"
              className="app-btn-primary app-btn-block"
              disabled={busy}
              onClick={() => void onChangePassword()}
            >
              更新密码
            </button>
          </div>
          {pwdMsg ? <AppMsg onDismiss={() => setPwdMsg('')}>{pwdMsg}</AppMsg> : null}
        </AppPush>
      ) : null}

      {sub === 'users' ? (
        <AppPush
          title="权限管理"
          scrollKey="users-list"
          onBack={() => setSub(null)}
          right={
            <button
              type="button"
              className="settings-push-action"
              onClick={() => setSub('create')}
            >
              创建
            </button>
          }
        >
          {listLoading ? (
            <p className="app-loading">加载中…</p>
          ) : listMsg ? (
            <div className="app-error">{listMsg}</div>
          ) : users.length === 0 ? (
            <p className="app-empty">暂无用户</p>
          ) : (
            <>
              <p className="settings-group-label">
                账号 {users.length} 个（管理员 {users.filter((u) => u.is_admin).length}）
              </p>
              <ul className="settings-group">
                {users.map((u) => (
                  <li key={u.id}>
                    <button
                      type="button"
                      className="settings-nav"
                      onClick={() => {
                        setDetailMsg('');
                        setResetPwd('');
                        setDeleteConfirm('');
                        setSub({ kind: 'detail', user: u });
                      }}
                    >
                      <span className="settings-nav__avatar" aria-hidden>
                        {u.username.slice(0, 1).toUpperCase()}
                      </span>
                      <span className="settings-nav__main">
                        <span className="settings-nav__title">{u.username}</span>
                        <span className="settings-nav__desc">
                          {u.is_admin ? '管理员' : '普通用户'}
                          {u.created_at ? `（${formatTime(u.created_at)}）` : ''}
                          {u.sessions ? `，在线 ${u.sessions}` : '，离线'}
                        </span>
                      </span>
                      <ChevronRight className="settings-nav__chev" size={16} strokeWidth={2.25} />
                    </button>
                  </li>
                ))}
              </ul>
            </>
          )}
        </AppPush>
      ) : null}

      {sub === 'create' ? (
        <AppPush
          title="创建用户"
          scrollKey="users-create"
          onBack={() => setSub('users')}
        >
          <section className="app-section">
            <div className="app-section-body">
              <label className="app-field">
                <span className="app-label">用户名</span>
                <input
                  autoComplete="off"
                  placeholder="3–32 位字母、数字或下划线"
                  maxLength={32}
                  value={newName}
                  onChange={(e) => setNewName(e.target.value)}
                />
              </label>
              <label className="app-field">
                <span className="app-label">密码</span>
                <input
                  type="password"
                  autoComplete="new-password"
                  placeholder="至少 8 位"
                  maxLength={128}
                  value={newPwd}
                  onChange={(e) => setNewPwd(e.target.value)}
                />
              </label>
              <div className="app-field user-create-role">
                <span className="app-label">角色</span>
                <div className="app-seg" role="tablist" aria-label="新用户角色">
                  {[
                    { value: false, label: '普通用户' },
                    { value: true, label: '管理员' },
                  ].map((opt) => (
                    <button
                      key={opt.label}
                      type="button"
                      role="tab"
                      aria-selected={newAdmin === opt.value}
                      className={cn('app-seg__btn', newAdmin === opt.value && 'app-seg__btn--active')}
                      onClick={() => setNewAdmin(opt.value)}
                    >
                      {opt.label}
                    </button>
                  ))}
                </div>
              </div>
            </div>
          </section>
          <AppFootnote>{PASSWORD_HINT}</AppFootnote>
          <div className="app-actions">
            <button
              type="button"
              className="app-btn-primary app-btn-block"
              disabled={busy}
              onClick={() => void onCreate()}
            >
              创建
            </button>
          </div>
          {createMsg ? <AppMsg onDismiss={() => setCreateMsg('')}>{createMsg}</AppMsg> : null}
        </AppPush>
      ) : null}

      {sub && typeof sub === 'object' && sub.kind === 'detail' ? (
        <AppPush
          title={sub.user.username}
          scrollKey={`users-detail-${sub.user.id}`}
          onBack={() => setSub('users')}
        >
          <ul className="settings-group">
            <li>
              <div className="settings-kv">
                <span className="settings-kv__key">角色</span>
                <span className="settings-kv__val">
                  {sub.user.is_admin ? '管理员' : '普通用户'}
                </span>
              </div>
            </li>
            {sub.user.created_at ? (
              <li>
                <div className="settings-kv">
                  <span className="settings-kv__key">创建</span>
                  <span className="settings-kv__val">{formatTime(sub.user.created_at)}</span>
                </div>
              </li>
            ) : null}
            <li>
              <div className="settings-kv">
                <span className="settings-kv__key">用户 ID</span>
                <span className="settings-kv__val">{sub.user.id}</span>
              </div>
            </li>
            <li>
              <div className="settings-kv">
                <span className="settings-kv__key">在线会话</span>
                <span className="settings-kv__val">
                  {sub.user.sessions ? `${sub.user.sessions} 个` : '无'}
                </span>
              </div>
            </li>
          </ul>

          {selfId === sub.user.id ? (
            <div className="app-actions">
              <button
                type="button"
                className="app-btn-secondary app-btn-block"
                onClick={() => setSub('password')}
              >
                修改自己的密码
              </button>
            </div>
          ) : (
            <>
              <p className="settings-group-label">重置密码</p>
              <section className="app-section">
                <div className="app-section-body">
                  <label className="app-field">
                    <span className="app-label">新密码</span>
                    <input
                      type="password"
                      autoComplete="new-password"
                      placeholder="至少 8 位"
                      maxLength={128}
                      value={resetPwd}
                      onChange={(e) => setResetPwd(e.target.value)}
                    />
                  </label>
                </div>
              </section>
              <AppFootnote>{PASSWORD_HINT}</AppFootnote>
              <div className="app-actions">
                <button
                  type="button"
                  className="app-btn-primary app-btn-block"
                  disabled={busy}
                  onClick={() => void onReset(sub.user)}
                >
                  重置密码
                </button>
              </div>

              <p className="settings-group-label settings-group-label--spaced">权限与会话</p>
              <ul className="settings-group">
                <li>
                  <button
                    type="button"
                    className="settings-nav"
                    disabled={busy}
                    onClick={() => void onToggleRole(sub.user)}
                  >
                    <span className="settings-nav__main">
                      <span className="settings-nav__title">
                        {sub.user.is_admin ? '取消管理员权限' : '设为管理员'}
                      </span>
                    </span>
                    <ChevronRight className="settings-nav__chev" size={16} strokeWidth={2.25} />
                  </button>
                </li>
                <li>
                  <button
                    type="button"
                    className="settings-nav"
                    disabled={busy || !sub.user.sessions}
                    onClick={() => void onRevokeSessions(sub.user)}
                  >
                    <span className="settings-nav__main">
                      <span className="settings-nav__title">下线所有会话</span>
                    </span>
                    <ChevronRight className="settings-nav__chev" size={16} strokeWidth={2.25} />
                  </button>
                </li>
              </ul>

              <p className="settings-group-label settings-group-label--spaced">危险操作</p>
              <section className="app-section">
                <div className="app-section-body">
                  <label className="app-field">
                    <span className="app-label">确认删除</span>
                    <input
                      autoComplete="off"
                      placeholder={sub.user.username}
                      value={deleteConfirm}
                      onChange={(e) => setDeleteConfirm(e.target.value)}
                    />
                  </label>
                </div>
              </section>
              <AppFootnote>请输入上方用户名以确认删除，操作不可恢复。</AppFootnote>
              <div className="app-actions">
                <button
                  type="button"
                  className="app-btn-danger app-btn-block"
                  disabled={busy || deleteConfirm !== sub.user.username}
                  onClick={() => void onDelete(sub.user)}
                >
                  删除用户
                </button>
              </div>
            </>
          )}
          <AppMsg onDismiss={() => setDetailMsg('')}>{detailMsg}</AppMsg>
        </AppPush>
      ) : null}
    </>
  );
}
