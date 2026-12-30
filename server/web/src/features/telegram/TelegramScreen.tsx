'use client';

import {
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Download,
  ExternalLink,
  FileText,
  FolderOpen,
  History,
  Layers,
  LoaderCircle,
  Music,
  Pause,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  Settings2,
  ShieldCheck,
  Trash2,
  Wifi,
} from 'lucide-react';
import { Fragment, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { AppCenterModal } from '@/components/ui/AppCenterModal';
import {
  tgAddBlacklist,
  tgAddTagLink,
  tgChats,
  tgClearLog,
  tgCreateTask,
  tgCreateTasksBatch,
  tgDefaults,
  tgDeleteBlacklist,
  tgDeleteTagLink,
  tgDeleteTask,
  tgHistory,
  tgHistoryFileUrl,
  tgHistoryGroups,
  tgIndexAutoScan,
  tgIndexMeta,
  tgIndexItems,
  tgIndexOverview,
  tgIndexScan,
  tgIndexStop,
  tgIndexTags,
  tgLogout,
  tgCommonChats,
  tgSaveCommonChats,
  tgPauseTask,
  tgPutRuntime,
  tgReconnect,
  tgReorganizeLocal,
  tgResetBlacklist,
  tgRuntime,
  tgBlacklist,
  tgSendCode,
  tgSignIn,
  tgStartTask,
  tgStatus,
  tgTaskDetail,
  tgTaskFiles,
  tgUpdateTask,
  tgTasks,
  tgTestConnection,
  tgTwoFa,
  type TelegramChat,
  type TelegramHistoryItem,
  type TelegramIndexCoverage,
  type TelegramIndexMeta,
  type TelegramStatus,
  type TelegramTask,
  type TelegramTaskFile,
} from '@/lib/api/telegram';
import { useTabPaneVisible } from '@/shell';

type ViewKey = 'tasks' | 'history' | 'index' | 'settings';

const MEDIA_OPTIONS = [
  { id: 'photo', label: '图片' },
  { id: 'video', label: '视频' },
  { id: 'document', label: '文件' },
  { id: 'audio', label: '音频' },
  { id: 'voice', label: '语音' },
  { id: 'video_note', label: '圆视频' },
];

function fmtSize(n?: number) {
  const v = Number(n || 0);
  if (!v) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let x = v;
  let i = 0;
  while (x >= 1024 && i < units.length - 1) {
    x /= 1024;
    i += 1;
  }
  return `${i === 0 ? x.toFixed(0) : x.toFixed(1)} ${units[i]}`;
}

function statusLabel(s: string) {
  switch (s) {
    case 'running':
      return '下载中';
    case 'paused':
      return '已暂停';
    case 'completed':
      return '已完成';
    case 'failed':
      return '失败';
    case 'pending':
      return '待开始';
    default:
      return s || '未知';
  }
}

function statusTone(s: string) {
  if (s === 'running') return 'run';
  if (s === 'completed') return 'ok';
  if (s === 'failed') return 'warn';
  if (s === 'paused') return 'mute';
  return 'wait';
}

function taskStatusLabel(t: TelegramTask) {
  const phase = t.live?.phase || '';
  if (t.status === 'running') {
    if (phase === 'indexing') return '索引中';
    if (phase === 'starting') return '启动中';
    if (t.download_mode === 'monitor' && (!phase || phase === 'monitor')) {
      return '监控中';
    }
    if (phase === 'paused') return '暂停中';
    return '下载中';
  }
  if (t.status === 'paused' && phase === 'paused') return '已暂停';
  return statusLabel(t.status);
}

function taskStatusTone(t: TelegramTask) {
  if (t.status === 'running') return 'run';
  return statusTone(t.status);
}

const TASK_FILE_LIMIT = 50;

function errText(e: unknown) {
  return e instanceof Error ? e.message : String(e);
}

type TagCountItem = { tag: string; count: number };
type TagBundleItem = { tags: string[]; count: number; manual?: boolean };

function pillKey(tags: string[]) {
  return tags
    .map((t) => t.trim().replace(/^#/, '').toLowerCase())
    .sort()
    .join('\u001f');
}

function buildTagCloud(
  tags: TagCountItem[],
  bundles: TagBundleItem[],
  manualLinks: string[][],
  blacklist: string[],
  q: string,
): {
  bundles: Array<{ tags: TagCountItem[]; count: number; manual?: boolean }>;
  solos: TagCountItem[];
} {
  const blocked = new Set(
    (blacklist || [])
      .map((t) => String(t || '').trim().replace(/^#/, '').toLowerCase())
      .filter(Boolean),
  );
  const cleanTags = (raw: string[]) => {
    const seen = new Set<string>();
    const out: string[] = [];
    for (const item of raw || []) {
      const name = String(item || '').trim().replace(/^#/, '');
      const key = name.toLowerCase();
      if (!name || blocked.has(key) || seen.has(key)) continue;
      seen.add(key);
      out.push(name);
    }
    return out;
  };
  const countBy = new Map<string, TagCountItem>();
  for (const t of tags) {
    const name = t.tag.trim().replace(/^#/, '');
    const key = name.toLowerCase();
    if (key && !blocked.has(key)) countBy.set(key, { ...t, tag: name });
  }
  const raw: Array<{ tags: string[]; count: number; manual?: boolean }> = [];
  const rawKeys = new Set<string>();
  for (const b of bundles) {
    const uniq = cleanTags(b.tags || []);
    if (uniq.length < 2) continue;
    const key = pillKey(uniq);
    if (!rawKeys.add(key)) continue;
    raw.push({ tags: uniq, count: Number(b.count) || 0, manual: !!b.manual });
  }
  const manualGroups: string[][] = [];
  for (const link of manualLinks || []) {
    const uniq = cleanTags(link || []);
    if (uniq.length < 2) continue;
    manualGroups.push(uniq);
    const key = pillKey(uniq);
    if (rawKeys.has(key)) {
      for (const r of raw) {
        if (pillKey(r.tags) === key) r.manual = true;
      }
    } else {
      rawKeys.add(key);
      raw.push({ tags: uniq, count: 0, manual: true });
    }
  }
  // 高频枢纽标签不参与传递合并，避免单个泛化标签把大量无关标签粘成巨型组
  const hubDegree = 6;
  const maxCluster = 16;
  const degree = new Map<string, number>();
  for (const b of raw) {
    for (const t of b.tags) {
      const key = t.toLowerCase();
      degree.set(key, (degree.get(key) || 0) + 1);
    }
  }
  const isHub = (t: string) => (degree.get(t.toLowerCase()) || 0) >= hubDegree;
  const parent = new Map<string, string>();
  const find = (x: string): string => {
    if (!parent.has(x)) {
      parent.set(x, x);
      return x;
    }
    let cur = x;
    while ((parent.get(cur) || cur) !== cur) cur = parent.get(cur) || cur;
    parent.set(x, cur);
    return cur;
  };
  const union = (a: string, b: string) => {
    const ra = find(a);
    const rb = find(b);
    if (ra !== rb) parent.set(rb, ra);
  };
  for (const b of raw) {
    if (b.manual) continue;
    const bridges = b.tags.filter((t) => !isHub(t));
    for (let i = 1; i < bridges.length; i += 1) {
      union(bridges[0].toLowerCase(), bridges[i].toLowerCase());
    }
  }
  // 手动关联无视 hubDegree 强制合并
  for (const link of manualGroups) {
    const first = link[0].toLowerCase();
    for (let i = 1; i < link.length; i += 1) {
      union(first, link[i].toLowerCase());
    }
  }
  const clusters = new Map<
    string,
    { display: Map<string, string>; count: number; manual: boolean }
  >();
  const addTo = (
    id: string,
    names: string[],
    count: number,
    manual: boolean,
  ) => {
    let c = clusters.get(id);
    if (!c) {
      c = { display: new Map(), count: 0, manual: false };
      clusters.set(id, c);
    }
    for (const name of names) c.display.set(name.toLowerCase(), name);
    c.count += count;
    if (manual) c.manual = true;
  };
  for (const b of raw) {
    if (b.manual) {
      const id = `c:${find(b.tags[0].toLowerCase())}`;
      addTo(id, b.tags, b.count, true);
      continue;
    }
    // 普通共现只合并非枢纽标签，枢纽标签不进入任何自动合并组
    const bridges = b.tags.filter((t) => !isHub(t));
    if (bridges.length >= 1) {
      const id = `c:${find(bridges[0].toLowerCase())}`;
      addTo(id, bridges, b.count, false);
    }
  }
  const merged: Array<{ tags: string[]; count: number; manual?: boolean }> = [];
  const mergedKeys = new Set<string>();
  const pushMerged = (names: string[], count: number, manual: boolean) => {
    const key = pillKey(names);
    if (mergedKeys.has(key)) return;
    mergedKeys.add(key);
    merged.push({ tags: names, count, manual });
  };
  for (const c of clusters.values()) {
    const names = [...c.display.values()];
    if (names.length < 2) continue;
    if (names.length > maxCluster && !c.manual) {
      // 超大类拆回原始共现组，保证任何情况下都不会出现巨型标签
      const keys = new Set(names.map((n) => n.toLowerCase()));
      for (const b of raw) {
        if (b.manual) continue;
        const bridged = b.tags.filter((t) => keys.has(t.toLowerCase()));
        if (bridged.length < 2) continue;
        pushMerged(bridged, b.count, false);
      }
      continue;
    }
    pushMerged(names, c.count, c.manual);
  }
  const query = q.trim().toLowerCase();
  const inBundle = new Set<string>();
  const outBundles: Array<{
    tags: TagCountItem[];
    count: number;
    manual?: boolean;
  }> = [];
  for (const group of merged) {
    const keys = group.tags.map((t) => t.toLowerCase());
    keys.forEach((k) => inBundle.add(k));
    const members = group.tags
      .map((name, i) => countBy.get(keys[i]) || { tag: name, count: 0 })
      .sort((a, b) => b.count - a.count || a.tag.localeCompare(b.tag, 'zh'));
    if (query && !members.some((m) => m.tag.toLowerCase().includes(query))) {
      continue;
    }
    outBundles.push({
      tags: members,
      count: group.count,
      manual: group.manual,
    });
  }
  outBundles.sort((a, b) => b.count - a.count);
  const solos: TagCountItem[] = [];
  for (const item of countBy.values()) {
    const key = item.tag.trim().toLowerCase();
    if (inBundle.has(key)) continue;
    if (query && !item.tag.toLowerCase().includes(query)) continue;
    solos.push(item);
  }
  solos.sort((a, b) => b.count - a.count || a.tag.localeCompare(b.tag, 'zh'));
  return { bundles: outBundles, solos };
}

function parseList(v: string): string[] {
  return v
    .split(/[,，\s]+/)
    .map((s) => s.trim().replace(/^#/, ''))
    .filter(Boolean);
}

function HistoryFilterSelect({
  value,
  options,
  placeholder,
  title,
  onChange,
  grow,
}: {
  value: string;
  options: Array<{ value: string; label: string }>;
  placeholder: string;
  title: string;
  onChange: (v: string) => void;
  grow?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const current = options.find((o) => o.value === value);
  return (
    <>
      <button
        type="button"
        className={`tg-select-trigger tg-filter-trigger${grow ? ' tg-filter-trigger--grow' : ''}`}
        onClick={() => setOpen(true)}
      >
        <span
          className={
            current
              ? 'tg-select-trigger__text'
              : 'tg-select-trigger__text is-placeholder'
          }
        >
          {current ? current.label : placeholder}
        </span>
        <ChevronDown size={15} aria-hidden />
      </button>
      {open ? (
        <AppCenterModal
          open
          title={title}
          onClose={() => setOpen(false)}
          cardClassName="tg-modal"
        >
          <div className="tg-picker-list">
            {options.map((o) => {
              const checked = o.value === value;
              return (
                <button
                  key={o.value || '__all__'}
                  type="button"
                  className={`tg-picker-item${checked ? ' is-checked' : ''}`}
                  onClick={() => {
                    setOpen(false);
                    onChange(o.value);
                  }}
                >
                  <span className="tg-picker-item__name">{o.label}</span>
                  <span className="tg-picker-item__meta">
                    {checked ? '已选' : '点击选择'}
                  </span>
                </button>
              );
            })}
          </div>
        </AppCenterModal>
      ) : null}
    </>
  );
}

export function TelegramScreen() {
  const visible = useTabPaneVisible();
  const [view, setView] = useState<ViewKey>('tasks');
  const [toast, setToast] = useState('');
  const toastTimer = useRef<number | null>(null);
  const showToast = useCallback((msg: string) => {
    setToast(msg);
    if (toastTimer.current) window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setToast(''), 2600);
  }, []);

  const [status, setStatus] = useState<TelegramStatus | null>(null);
  const [tasks, setTasks] = useState<TelegramTask[]>([]);
  const [chats, setChats] = useState<TelegramChat[]>([]);
  const [chatsLoading, setChatsLoading] = useState(false);
  const [historyItems, setHistoryItems] = useState<TelegramHistoryItem[]>([]);
  const [historyTotal, setHistoryTotal] = useState(0);
  const [historyQ, setHistoryQ] = useState('');
  const [historyStatus, setHistoryStatus] = useState('done');
  const [historyChatId, setHistoryChatId] = useState('');
  const [historyMediaType, setHistoryMediaType] = useState('');
  const [historyGroups, setHistoryGroups] = useState<
    Array<{ chat_id: string; chat_title: string; count: number }>
  >([]);
  const [historyMore, setHistoryMore] = useState(false);
  const [historyLoading, setHistoryLoading] = useState(false);
  const [createOpen, setCreateOpen] = useState(false);
  const [createPresetChat, setCreatePresetChat] = useState<TelegramChat | null>(
    null,
  );
  const [logTask, setLogTask] = useState<TelegramTask | null>(null);
  const [settingsTask, setSettingsTask] = useState<TelegramTask | null>(null);
  const [fileModal, setFileModal] = useState<{
    task: TelegramTask;
    kind: 'matches' | 'done' | 'queue';
  } | null>(null);
  const [fileItems, setFileItems] = useState<TelegramTaskFile[]>([]);
  const [fileActive, setFileActive] = useState<
    Array<{
      message_id?: number;
      file_name?: string;
      bytes?: number;
      size?: number;
      speed?: number;
    }>
  >([]);
  const [fileTotal, setFileTotal] = useState(0);
  const [fileOffset, setFileOffset] = useState(0);
  const [fileLoading, setFileLoading] = useState(false);
  const [busy, setBusy] = useState('');
  const [previewId, setPreviewId] = useState<number | null>(null);
  const tasksRef = useRef<TelegramTask[]>([]);
  tasksRef.current = tasks;
  const overlayOpenRef = useRef(false);
  overlayOpenRef.current = Boolean(
    createOpen || logTask || settingsTask || fileModal || previewId != null,
  );

  const refreshStatus = useCallback(async () => {
    try {
      const st = await tgStatus();
      setStatus(st);
    } catch {
      /* ignore */
    }
  }, []);

  const refreshTasks = useCallback(async () => {
    try {
      const res = await tgTasks();
      setTasks(res.tasks || []);
    } catch {
      /* ignore */
    }
  }, []);

  const refreshChats = useCallback(async () => {
    setChatsLoading(true);
    try {
      const res = await tgChats('');
      setChats(res.chats || []);
      if (res.ok === false && res.message) showToast(res.message);
    } catch (e) {
      showToast(errText(e));
    } finally {
      setChatsLoading(false);
    }
  }, [showToast]);

  const fetchHistoryPage = useCallback(
    async (
      q: string,
      status: string,
      chatId: string,
      mediaType: string,
      offset: number,
      append: boolean,
    ) => {
      if (append) setHistoryMore(true);
      else setHistoryLoading(true);
      try {
        const [res, groups] = await Promise.all([
          tgHistory({
            q,
            chat_id: chatId || undefined,
            status,
            media_type: mediaType || undefined,
            limit: 60,
            offset,
          }),
          tgHistoryGroups({ q, status }),
        ]);
        const items = res.items || [];
        setHistoryItems((prev) => (append ? [...prev, ...items] : items));
        setHistoryTotal(Number(res.total || 0));
        setHistoryGroups(groups.groups || []);
      } catch (e) {
        showToast(errText(e));
      } finally {
        if (append) setHistoryMore(false);
        else setHistoryLoading(false);
      }
    },
    [showToast],
  );

  const refreshHistory = useCallback(
    async (q: string) => {
      await fetchHistoryPage(
        q,
        historyStatus,
        historyChatId,
        historyMediaType,
        0,
        false,
      );
    },
    [fetchHistoryPage, historyStatus, historyChatId, historyMediaType],
  );

  useEffect(() => {
    if (!visible) return;
    void refreshStatus();
    void refreshTasks();
  }, [visible, refreshStatus, refreshTasks]);

  useEffect(() => {
    if (!visible) return;
    if (view === 'settings' || view === 'index') {
      if (chats.length === 0) void refreshChats();
    }
    if (view === 'history') void refreshHistory(historyQ);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [view, visible]);

  useEffect(() => {
    if (!visible) return;
    let stopped = false;
    let timer: number | null = null;
    const tick = async () => {
      if (stopped) return;
      if (!document.hidden && !overlayOpenRef.current) {
        await Promise.all([refreshTasks(), refreshStatus()]);
      }
      const busyNow = tasksRef.current.some(
        (t) => t.status === 'running' || t.live?.phase === 'indexing',
      );
      const delay = document.hidden ? 8000 : busyNow ? 2000 : 5000;
      timer = window.setTimeout(() => void tick(), delay);
    };
    timer = window.setTimeout(() => void tick(), 1500);
    return () => {
      stopped = true;
      if (timer) window.clearTimeout(timer);
    };
  }, [visible, refreshTasks, refreshStatus]);

  const authorized = Boolean(status?.authorized && status?.connected);
  const needsLogin = Boolean(status) && !authorized;
  const connectedUser = status?.user;

  const loadTaskFiles = useCallback(
    async (taskId: number, kind: 'matches' | 'done' | 'queue', offset: number) => {
      setFileLoading(true);
      try {
        const res = await tgTaskFiles(taskId, kind, TASK_FILE_LIMIT, offset);
        setFileItems(res.items || []);
        setFileActive(res.active || []);
        setFileTotal(Number(res.total || 0));
        setFileOffset(offset);
      } catch (e) {
        showToast(errText(e));
      } finally {
        setFileLoading(false);
      }
    },
    [showToast],
  );

  function openTaskFiles(task: TelegramTask, kind: 'matches' | 'done' | 'queue') {
    setFileModal({ task, kind });
    setFileItems([]);
    setFileActive([]);
    setFileTotal(0);
    setFileOffset(0);
    void loadTaskFiles(task.id, kind, 0);
  }

  useEffect(() => {
    if (!fileModal || fileModal.task.status !== 'running') return;
    const timer = window.setInterval(() => {
      void loadTaskFiles(fileModal.task.id, fileModal.kind, fileOffset);
    }, 3000);
    return () => window.clearInterval(timer);
  }, [fileModal, fileOffset, loadTaskFiles]);

  const previewList = historyItems;
  const previewIndex = previewId == null ? -1 : previewList.findIndex((x) => x.id === previewId);
  const previewItem = previewIndex >= 0 ? previewList[previewIndex] : null;

  async function clearTaskLog(taskId: number) {
    try {
      await tgClearLog(taskId);
      setLogTask((prev) => (prev && prev.id === taskId ? { ...prev, last_log: '' } : prev));
      await refreshTasks();
    } catch (e) {
      showToast(errText(e));
    }
  }

  async function runTaskAction(
    key: string,
    fn: () => Promise<unknown>,
    after?: () => void,
  ) {
    if (busy) return;
    setBusy(key);
    try {
      await fn();
      after?.();
      await refreshTasks();
      await refreshStatus();
    } catch (e) {
      showToast(errText(e));
    } finally {
      setBusy('');
    }
  }

  return (
    <div className="app-hub media-hub-root tg-hub">
      <div className="media-hub__top">
        <div className="media-hub__top-row">
          <h1 className="app-hub__title">Telegram</h1>
          <span
            className={`tg-status-chip ${
              authorized ? 'is-ok' : status?.connecting ? 'is-warn' : 'is-off'
            }`}
          >
            <span className="tg-status-chip__dot" aria-hidden />
            {authorized
              ? connectedUser?.username
                ? `@${connectedUser.username}`
                : '已连接'
              : status?.connecting
                ? '连接中'
                : '未连接'}
          </span>
        </div>
      </div>

      <div className="tg-seg" role="tablist" aria-label="Telegram 管理">
        {(
          [
            ['tasks', '任务', Download],
            ['history', '历史', History],
            ['index', '索引', Layers],
            ['settings', '设置', Settings2],
          ] as Array<[ViewKey, string, typeof Download]>
        ).map(([id, label, Icon]) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={view === id}
            className={view === id ? 'tg-seg__btn is-active' : 'tg-seg__btn'}
            onClick={() => setView(id)}
          >
            <Icon size={15} strokeWidth={2} aria-hidden />
            {label}
          </button>
        ))}
      </div>

      <div className="app-hub__scroll tg-scroll">
        {needsLogin && view !== 'settings' ? (
          <div className="tg-auth-center">
            <p className="tg-auth-center__text">
              {status?.api_configured
                ? '尚未登录 Telegram，请到设置中完成手机号验证码登录'
                : '请先配置 Telegram API_ID 与 API_HASH'}
            </p>
            <button
              type="button"
              className="tg-btn tg-btn--primary"
              onClick={() => setView('settings')}
            >
              去设置
            </button>
          </div>
        ) : null}

        {view === 'tasks' && !needsLogin ? (
          <section className="tg-section">
            <div className="tg-section__head">
              <div className="sht-section__label">下载任务</div>
              <div className="tg-section__actions">
                <span className="sht-section__count">{tasks.length}</span>
                <button
                  type="button"
                  className="tg-btn tg-btn--primary"
                  onClick={() => {
                    setCreatePresetChat(null);
                    setCreateOpen(true);
                    if (chats.length === 0) void refreshChats();
                  }}
                >
                  <Plus size={15} aria-hidden /> 新建任务
                </button>
              </div>
            </div>
            {tasks.length === 0 ? (
              <p className="tg-empty">
                还没有下载任务。点击「新建任务」选择群组并按标签 / 日期自动建夹下载。
              </p>
            ) : (
              <div className="tg-task-list">
                {tasks.map((t) => {
                  const liveList = t.live?.current || [];
                  const phase = t.live?.phase || '';
                  const isMonitor = t.download_mode === 'monitor';
                  const totalBytes = liveList.reduce(
                    (sum, it) => sum + Number(it.bytes || 0),
                    0,
                  );
                  const totalSize = liveList.reduce(
                    (sum, it) => sum + Number(it.size || 0),
                    0,
                  );
                  const running = t.status === 'running';
                  const slotCount = Math.max(
                    Number(t.concurrency) || 1,
                    liveList.length,
                    2,
                  );
                  const matchN = Number(t.tag_match_count ?? 0);
                  const processedN = Number(
                    t.tag_processed_count ?? t.downloaded_count ?? 0,
                  );
                  const queueN = Number(t.queue_count ?? 0);
                  const indexN = Number(t.index_media_count ?? 0);
                  const monitorNoFilter =
                    isMonitor &&
                    !(t.include_tags || []).length &&
                    !(t.caption_keywords || []).length;
                  return (
                    <article
                      key={t.id}
                      className={`tg-task-card tg-task-card--${t.status || 'idle'}`}
                    >
                      <div className="tg-task-card__head">
                        <div className="tg-task-card__title">
                          <span className="tg-task-card__name">
                            {t.chat_title || t.chat_id}
                          </span>
                          <span
                            className={`tg-chip ${
                              isMonitor ? 'tg-chip--run' : 'tg-chip--mute'
                            }`}
                          >
                            {isMonitor ? '监控' : '时间顺序'}
                          </span>
                          <span className={`tg-chip tg-chip--${taskStatusTone(t)}`}>
                            {taskStatusLabel(t)}
                          </span>
                        </div>
                        <div className="tg-task-card__ops">
                          {running ? (
                            <button
                              type="button"
                              className="tg-icon-btn"
                              title="暂停"
                              disabled={busy !== ''}
                              onClick={() =>
                                runTaskAction(`pause-${t.id}`, () =>
                                  tgPauseTask(t.id),
                                )
                              }
                            >
                              <Pause size={16} aria-hidden />
                            </button>
                          ) : (
                            <button
                              type="button"
                              className="tg-icon-btn"
                              title={t.status === 'paused' ? '继续' : '开始'}
                              disabled={busy !== ''}
                              onClick={() =>
                                runTaskAction(`start-${t.id}`, () =>
                                  tgStartTask(t.id),
                                )
                              }
                            >
                              <Play size={16} aria-hidden />
                            </button>
                          )}
                          <button
                            type="button"
                            className="tg-icon-btn"
                            title="任务设置"
                            onClick={() => setSettingsTask(t)}
                          >
                            <Settings2 size={16} aria-hidden />
                          </button>
                          <button
                            type="button"
                            className="tg-icon-btn"
                            title="日志"
                            onClick={() => {
                              setLogTask(t);
                              void tgTaskDetail(t.id)
                                .then((d) => setLogTask(d))
                                .catch(() => {});
                            }}
                          >
                            <History size={16} aria-hidden />
                          </button>
                          <button
                            type="button"
                            className="tg-icon-btn tg-icon-btn--danger"
                            title="删除任务"
                            disabled={busy !== ''}
                            onClick={() => {
                              if (!window.confirm('删除该任务记录？已下载文件不会删除')) {
                                return;
                              }
                              void runTaskAction(`del-${t.id}`, () =>
                                tgDeleteTask(t.id),
                              );
                            }}
                          >
                            <Trash2 size={16} aria-hidden />
                          </button>
                        </div>
                      </div>
                      <div className="tg-task-stats">
                        <button
                          type="button"
                          className="tg-task-stat"
                          title="查看匹配文件"
                          onClick={() => openTaskFiles(t, 'matches')}
                        >
                          <strong>{matchN}</strong>
                          <span>命中</span>
                        </button>
                        <button
                          type="button"
                          className="tg-task-stat"
                          title="查看已处理文件"
                          onClick={() => openTaskFiles(t, 'done')}
                        >
                          <strong>{processedN}</strong>
                          <span>已处理</span>
                        </button>
                        <button
                          type="button"
                          className="tg-task-stat"
                          title="查看队列文件"
                          onClick={() => openTaskFiles(t, 'queue')}
                        >
                          <strong>{queueN}</strong>
                          <span>队列</span>
                        </button>
                        <span className="tg-task-stat is-static" title="群组索引媒体数">
                          <strong>{indexN}</strong>
                          <span>索引</span>
                        </span>
                      </div>
                      {monitorNoFilter ? (
                        <button
                          type="button"
                          className="tg-task-card__hint"
                          onClick={() => setSettingsTask(t)}
                        >
                          未选标签，等待配置，点击设置标签或关键词
                        </button>
                      ) : !running && queueN > 0 ? (
                        <button
                          type="button"
                          className="tg-task-card__hint"
                          disabled={busy !== ''}
                          onClick={() =>
                            runTaskAction(`start-${t.id}`, () => tgStartTask(t.id))
                          }
                        >
                          索引仍有 {queueN} 条命中未下载，点击开始补下
                        </button>
                      ) : null}
                      <div className="tg-task-card__panel">
                        {phase === 'indexing' && t.live?.index ? (
                          <div className="tg-task-card__live allow-select">
                            索引中：已扫 {t.live.index.scanned_count ?? 0} · 媒体{' '}
                            {t.live.index.media_count ?? 0} · 到消息{' '}
                            {t.live.index.last_message_id ?? 0}
                            {t.live.index.last_error
                              ? ` · ${t.live.index.last_error}`
                              : ''}
                          </div>
                        ) : null}
                        <div className="tg-task-card__live allow-select">
                            {Array.from({ length: slotCount }).map((_, idx) => {
                              const it = liveList[idx];
                              if (!it) {
                                return (
                                  <div
                                    key={`${t.id}-slot-${idx}`}
                                    className="tg-worker-row is-idle"
                                  >
                                    <div className="tg-worker-row__head">
                                      {slotCount > 1 ? (
                                        <span className="tg-worker-row__slot">
                                          W{idx + 1}
                                        </span>
                                      ) : null}
                                      <span className="tg-worker-row__name">
                                        空闲
                                      </span>
                                    </div>
                                    <div className="tg-worker-row__bar">
                                      <span style={{ width: '0%' }} />
                                    </div>
                                  </div>
                                );
                              }
                              const itBytes = Number(it.bytes || 0);
                              const itSize = Number(it.size || 0);
                              const pct =
                                itSize > 0
                                  ? Math.min(100, (itBytes * 100) / itSize)
                                  : 0;
                              return (
                                <div
                                  key={`${t.id}-${it.message_id ?? idx}`}
                                  className={`tg-worker-row${
                                    phase === 'paused' ? ' is-paused' : ''
                                  }`}
                                >
                                  <div className="tg-worker-row__head">
                                    {slotCount > 1 ? (
                                      <span className="tg-worker-row__slot">
                                        W{idx + 1}
                                      </span>
                                    ) : null}
                                    <span className="tg-worker-row__name">
                                      {phase === 'paused' ? '已暂停：' : '正在下载：'}
                                      {it.file_name || ''}
                                    </span>
                                    <span className="tg-worker-row__meta">
                                      {itSize
                                        ? `${Math.floor(pct)}% · ${fmtSize(
                                            itBytes,
                                          )} / ${fmtSize(itSize)}`
                                        : ''}
                                      {it.speed
                                        ? ` · ${fmtSize(it.speed)}/s`
                                        : ''}
                                    </span>
                                  </div>
                                  <div className="tg-worker-row__bar">
                                    <span style={{ width: `${pct}%` }} />
                                  </div>
                                </div>
                              );
                            })}
                            {liveList.length > 1 ? (
                              <div className="tg-worker-row is-total">
                                合计 {fmtSize(totalBytes)}
                                {totalSize ? ` / ${fmtSize(totalSize)}` : ''}
                              </div>
                            ) : null}
                          </div>
                        {t.last_error ? (
                          <div className="tg-task-card__err allow-select">
                            {t.last_error}
                          </div>
                        ) : null}
                      </div>
                    </article>
                  );
                })}
              </div>
            )}
          </section>
        ) : null}

        {view === 'history' && !needsLogin ? (
          <section className="tg-section">
            <div className="tg-search">
              <Search size={16} aria-hidden />
              <input
                value={historyQ}
                placeholder="搜索文件名 / 群组"
                onChange={(e) => setHistoryQ(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') void refreshHistory(historyQ);
                }}
              />
              <button
                type="button"
                className="tg-btn"
                onClick={() => void refreshHistory(historyQ)}
              >
                <RefreshCw size={14} aria-hidden />
              </button>
            </div>
            <div className="tg-history-filters">
              <HistoryFilterSelect
                value={historyStatus}
                title="状态筛选"
                placeholder="全部状态"
                options={[
                  { value: 'done', label: '已完成' },
                  { value: 'failed', label: '失败' },
                  { value: 'all', label: '全部状态' },
                ]}
                onChange={(id) => {
                  setHistoryStatus(id);
                  setHistoryChatId('');
                  void fetchHistoryPage(historyQ, id, '', historyMediaType, 0, false);
                }}
              />
              <HistoryFilterSelect
                value={historyMediaType}
                title="类型筛选"
                placeholder="全部类型"
                options={[
                  { value: '', label: '全部类型' },
                  { value: 'video', label: '视频' },
                  { value: 'photo', label: '图片' },
                  { value: 'document', label: '文件' },
                  { value: 'audio', label: '音频' },
                ]}
                onChange={(id) => {
                  setHistoryMediaType(id);
                  void fetchHistoryPage(
                    historyQ,
                    historyStatus,
                    historyChatId,
                    id,
                    0,
                    false,
                  );
                }}
              />
              {historyGroups.length > 0 ? (
                <HistoryFilterSelect
                  grow
                  value={historyChatId}
                  title="群组筛选"
                  placeholder="全部群组"
                  options={[
                    { value: '', label: '全部群组' },
                    ...historyGroups.map((g) => ({
                      value: g.chat_id,
                      label: `${g.chat_title || g.chat_id} (${g.count})`,
                    })),
                  ]}
                  onChange={(id) => {
                    setHistoryChatId(id);
                    void fetchHistoryPage(
                      historyQ,
                      historyStatus,
                      id,
                      historyMediaType,
                      0,
                      false,
                    );
                  }}
                />
              ) : null}
            </div>
            <div className="tg-section__head">
              <div className="sht-section__label">下载历史</div>
              <span className="sht-section__count">{historyTotal}</span>
            </div>
            {historyLoading && historyItems.length === 0 ? (
              <p className="tg-empty">
                <LoaderCircle size={16} className="tg-spin" aria-hidden /> 加载中…
              </p>
            ) : historyItems.length === 0 ? (
              <p className="tg-empty">暂无下载记录</p>
            ) : (
              <div className="tg-history-list">
                {historyItems.map((it, idx) => {
                  const kind = it.media_kind || 'file';
                  const url = tgHistoryFileUrl(it.id);
                  const canPreview = Boolean(it.previewable) && !it.file_missing;
                  const when = (it.created_at || '').replace('T', ' ').slice(0, 19);
                  const day = (it.created_at || '').slice(0, 10);
                  const prevDay =
                    idx > 0
                      ? (historyItems[idx - 1].created_at || '').slice(0, 10)
                      : '';
                  const showDay = Boolean(day) && day !== prevDay;
                  return (
                    <Fragment key={it.id}>
                      {showDay ? (
                        <div className="tg-history-day">{day}</div>
                      ) : null}
                    <div className="tg-history-item">
                      <button
                        type="button"
                        className="tg-history-thumb"
                        title="点击预览"
                        onClick={() => setPreviewId(it.id)}
                      >
                        {it.file_missing ? (
                          <FileText size={18} aria-hidden />
                        ) : kind === 'image' && canPreview ? (
                          <img src={url} alt="" loading="lazy" decoding="async" />
                        ) : (
                          <>
                            {kind === 'video' && canPreview ? (
                              <video
                                src={`${url}#t=0.1`}
                                muted
                                playsInline
                                preload="metadata"
                              />
                            ) : kind === 'audio' ? (
                              <Music size={18} aria-hidden />
                            ) : (
                              <FileText size={18} aria-hidden />
                            )}
                            {kind === 'video' && canPreview ? (
                              <span className="tg-history-thumb__play" aria-hidden>
                                <Play size={11} />
                              </span>
                            ) : null}
                          </>
                        )}
                      </button>
                      <button
                        type="button"
                        className="tg-history-item__main is-btn"
                        onClick={() => setPreviewId(it.id)}
                      >
                        <span className="tg-history-item__name allow-select">
                          {it.file_name || it.file_path}
                        </span>
                        <span className="tg-history-item__meta">
                          {it.chat_title || it.chat_id} · {it.media_type} ·{' '}
                          {fmtSize(it.size)}
                          {when ? ` · ${when}` : ''}
                        </span>
                        {it.status !== 'done' && it.error ? (
                          <span className="tg-history-item__err allow-select">
                            {it.error}
                          </span>
                        ) : null}
                      </button>
                    </div>
                    </Fragment>
                  );
                })}
                {historyItems.length < historyTotal ? (
                  <button
                    type="button"
                    className="tg-btn"
                    disabled={historyMore}
                    onClick={() =>
                      void fetchHistoryPage(
                        historyQ,
                        historyStatus,
                        historyChatId,
                        historyMediaType,
                        historyItems.length,
                        true,
                      )
                    }
                  >
                    {historyMore ? '加载中…' : `加载更多（${historyItems.length}/${historyTotal}）`}
                  </button>
                ) : null}
              </div>
            )}
          </section>
        ) : null}

        {view === 'index' && !needsLogin ? (
          <IndexPanel
            chats={chats}
            loading={chatsLoading}
            onRefresh={() => void refreshChats()}
            onNewTask={(chat) => {
              setCreatePresetChat(chat);
              setCreateOpen(true);
            }}
            showToast={showToast}
          />
        ) : null}

        {view === 'settings' ? (
          <SettingsPanel
            status={status}
            onStatus={setStatus}
            showToast={showToast}
            onConnected={() => {
              void refreshStatus();
              void refreshChats();
            }}
          />
        ) : null}
      </div>

      {settingsTask ? (
        <TaskSettingsModal
          task={settingsTask}
          onClose={() => setSettingsTask(null)}
          onSaved={async () => {
            setSettingsTask(null);
            showToast('任务设置已保存');
            await refreshTasks();
          }}
          onError={(m) => showToast(m)}
          onToast={showToast}
        />
      ) : null}

      {createOpen ? (
        <CreateTaskModal
          preset={createPresetChat}
          onClose={() => setCreateOpen(false)}
          onCreated={async () => {
            setCreateOpen(false);
            showToast('任务已创建');
            await refreshTasks();
          }}
          onError={(m) => showToast(m)}
        />
      ) : null}

      <AppCenterModal
        open={Boolean(logTask)}
        title="任务日志"
        onClose={() => setLogTask(null)}
        headAction={
          logTask ? (
            <button
              type="button"
              className="tg-btn"
              onClick={() => void clearTaskLog(logTask.id)}
            >
              清空日志
            </button>
          ) : null
        }
      >
        <pre className="tg-log allow-select">
          {logTask?.last_log || '暂无日志'}
        </pre>
      </AppCenterModal>

      <AppCenterModal
        open={Boolean(fileModal)}
        title={
          fileModal
            ? `${
                fileModal.kind === 'matches'
                  ? '匹配文件'
                  : fileModal.kind === 'done'
                    ? '已处理文件'
                    : '队列文件'
              } · ${fileModal.task.chat_title || fileModal.task.chat_id}`
            : ''
        }
        onClose={() => setFileModal(null)}
        cardClassName="tg-modal tg-modal--wide"
        headAction={
          fileModal ? (
            <button
              type="button"
              className="tg-btn"
              disabled={fileLoading}
              onClick={() =>
                void loadTaskFiles(fileModal.task.id, fileModal.kind, fileOffset)
              }
            >
              <RefreshCw size={14} aria-hidden /> 刷新
            </button>
          ) : null
        }
        footer={
          fileModal ? (
            <div className="tg-file-pager">
              <button
                type="button"
                className="tg-btn"
                disabled={fileLoading || fileOffset <= 0}
                onClick={() =>
                  void loadTaskFiles(
                    fileModal.task.id,
                    fileModal.kind,
                    Math.max(0, fileOffset - TASK_FILE_LIMIT),
                  )
                }
              >
                上一页
              </button>
              <span>
                {fileTotal === 0
                  ? '0 / 0'
                  : `${fileOffset + 1}-${Math.min(
                      fileOffset + TASK_FILE_LIMIT,
                      fileTotal,
                    )} / ${fileTotal}`}
              </span>
              <button
                type="button"
                className="tg-btn"
                disabled={
                  fileLoading || fileOffset + TASK_FILE_LIMIT >= fileTotal
                }
                onClick={() =>
                  void loadTaskFiles(
                    fileModal.task.id,
                    fileModal.kind,
                    fileOffset + TASK_FILE_LIMIT,
                  )
                }
              >
                下一页
              </button>
            </div>
          ) : null
        }
      >
        {fileModal ? (
          <>
            {fileModal.kind !== 'done' && fileActive.length > 0 ? (
              <div className="tg-file-active">
                <div className="tg-file-section-label">正在下载</div>
                {fileActive.map((a, idx) => {
                  const ab = Number(a.bytes || 0);
                  const asz = Number(a.size || 0);
                  const pct = asz > 0 ? Math.min(100, (ab * 100) / asz) : 0;
                  return (
                    <div
                      key={'active-' + (a.message_id ?? idx)}
                      className="tg-file-active__item"
                    >
                      <div className="tg-file-active__head">
                        <span className="tg-file-active__name">
                          {a.file_name || '消息 #' + (a.message_id ?? '')}
                        </span>
                        <span className="tg-file-active__meta">
                          {asz
                            ? Math.floor(pct) +
                              '% · ' +
                              fmtSize(ab) +
                              ' / ' +
                              fmtSize(asz)
                            : ''}
                          {a.speed ? ' · ' + fmtSize(a.speed) + '/s' : ''}
                        </span>
                      </div>
                      <div className="tg-file-active__bar">
                        <span style={{ width: pct + '%' }} />
                      </div>
                    </div>
                  );
                })}
              </div>
            ) : null}
            {fileLoading && fileItems.length === 0 ? (
              <p className="tg-empty">
                <LoaderCircle size={16} className="tg-spin" aria-hidden /> 加载中…
              </p>
            ) : fileItems.length === 0 ? (
              <p className="tg-empty">暂无数据</p>
            ) : (
              <div className="tg-file-list">
                {fileItems.map((it, idx) => {
                  const tags = it.tags || [];
                  const rest = (it.caption || '')
                    .replace(/#\S+/g, ' ')
                    .replace(/\s+/g, ' ')
                    .trim();
                  const chip = it.status
                    ? it.status === 'done'
                      ? '完成'
                      : '失败'
                    : it.completed
                      ? '已处理'
                      : '';
                  return (
                    <div
                      key={
                        fileModal.kind + '-' + (it.message_id ?? it.id ?? idx)
                      }
                      className="tg-file-item"
                    >
                      <div className="tg-file-item__main">
                        <span className="tg-file-item__name allow-select">
                          {it.file_name ||
                            it.file_path ||
                            '消息 #' + (it.message_id ?? '')}
                        </span>
                        {rest ? (
                          <span
                            className="tg-file-item__caption"
                            title={it.caption || ''}
                          >
                            {rest}
                          </span>
                        ) : null}
                        {tags.length > 0 ? (
                          <div className="tg-file-item__tags">
                            {tags.slice(0, 6).map((tg) => (
                              <span key={tg} className="tg-tag">
                                {tg.replace(/^#/, '')}
                              </span>
                            ))}
                          </div>
                        ) : null}
                        <span className="tg-file-item__meta">
                          {it.message_id ? '消息 #' + it.message_id : ''}
                          {it.media_type ? ' · ' + it.media_type : ''}
                          {it.size ? ' · ' + fmtSize(it.size) : ''}
                          {it.msg_date
                            ? ' · ' +
                              String(it.msg_date)
                                .slice(0, 16)
                                .replace('T', ' ')
                            : ''}
                          {it.error ? ' · ' + it.error : ''}
                        </span>
                      </div>
                      {chip ? (
                        <span
                          className={
                            'tg-chip ' +
                            (it.status && it.status !== 'done'
                              ? 'tg-chip--warn'
                              : 'tg-chip--ok')
                          }
                        >
                          {chip}
                        </span>
                      ) : null}
                    </div>
                  );
                })}
              </div>
            )}
          </>
        ) : null}
      </AppCenterModal>

      <AppCenterModal
        open={Boolean(previewItem)}
        title={previewItem?.file_name || previewItem?.file_path || '媒体预览'}
        onClose={() => setPreviewId(null)}
        cardClassName="tg-modal tg-modal--wide tg-preview"
        headAction={
          previewItem ? (
            <a
              className="tg-btn tg-preview__open"
              href={tgHistoryFileUrl(previewItem.id)}
              target="_blank"
              rel="noreferrer"
            >
              <ExternalLink size={14} aria-hidden /> 新窗口
            </a>
          ) : null
        }
        footer={
          previewItem ? (
            <div className="tg-preview__pager">
              <button
                type="button"
                className="tg-icon-btn tg-preview__nav"
                title="上一项"
                disabled={previewIndex <= 0}
                onClick={() => setPreviewId(previewList[previewIndex - 1].id)}
              >
                <ChevronLeft size={17} aria-hidden />
              </button>
              <span className="tg-preview__counter">
                {previewIndex + 1} / {previewList.length}
              </span>
              <button
                type="button"
                className="tg-icon-btn tg-preview__nav"
                title="下一项"
                disabled={previewIndex < 0 || previewIndex >= previewList.length - 1}
                onClick={() => setPreviewId(previewList[previewIndex + 1].id)}
              >
                <ChevronRight size={17} aria-hidden />
              </button>
            </div>
          ) : null
        }
      >
        {previewItem ? (
          <div className="tg-preview__body" data-kind={previewItem.media_kind || 'file'}>
            <div className="tg-preview__stage">
              {previewItem.media_kind === 'image' && previewItem.previewable ? (
                <img
                  className="tg-preview__media"
                  src={tgHistoryFileUrl(previewItem.id)}
                  alt={previewItem.file_name}
                />
              ) : previewItem.media_kind === 'video' && previewItem.previewable ? (
                <video
                  key={previewItem.id}
                  className="tg-preview__media"
                  src={tgHistoryFileUrl(previewItem.id)}
                  controls
                  playsInline
                  autoPlay
                  preload="metadata"
                />
              ) : previewItem.media_kind === 'audio' && previewItem.previewable ? (
                <div className="tg-preview__audio-wrap">
                  <span className="tg-preview__audio-icon">
                    <Music size={26} aria-hidden />
                  </span>
                  <span className="tg-preview__audio-name">
                    {previewItem.file_name}
                  </span>
                  <audio
                    key={previewItem.id}
                    className="tg-preview__audio"
                    src={tgHistoryFileUrl(previewItem.id)}
                    controls
                    autoPlay
                    preload="metadata"
                  />
                </div>
              ) : (
                <div className="tg-preview__fallback">
                  <span className="tg-preview__audio-icon">
                    <FileText size={26} aria-hidden />
                  </span>
                  <span>该文件类型不支持内嵌预览</span>
                  <span className="tg-preview__fallback-sub">
                    可点击右上角「新窗口」打开
                  </span>
                </div>
              )}
              <span className="tg-preview__kind">
                {previewItem.media_kind === 'image'
                  ? '图片'
                  : previewItem.media_kind === 'video'
                    ? '视频'
                    : previewItem.media_kind === 'audio'
                      ? '音频'
                      : '文件'}
              </span>
            </div>
            <div className="tg-preview__meta">
              <span className="tg-preview__chip tg-preview__chip--strong">
                {previewItem.chat_title || previewItem.chat_id}
              </span>
              <span className="tg-preview__chip">{previewItem.media_type}</span>
              <span className="tg-preview__chip">{fmtSize(previewItem.size)}</span>
              <span className="tg-preview__chip">
                {(previewItem.created_at || '').replace('T', ' ').slice(0, 16)}
              </span>
            </div>
          </div>
        ) : null}
      </AppCenterModal>

      {toast ? (
        <div className="tg-toast" role="status">
          {toast}
        </div>
      ) : null}
    </div>
  );
}

/* ────────────────────────── 标签选择器（新建/任务设置共用） ────────────────────────── */

function relatedTagsOf(related: Record<string, string[]>, tag: string): string[] {
  const key = tag.trim().replace(/^#/, '').toLowerCase();
  if (!key) return [];
  if (related[key]) return related[key];
  const hit = Object.keys(related).find((k) => k.toLowerCase() === key);
  return hit ? related[hit] || [] : [];
}

function TagPickerModal({
  chatId,
  chatTitle,
  initialTags,
  onApply,
  onClose,
  onError,
}: {
  chatId: string;
  chatTitle?: string;
  initialTags: string[];
  onApply: (tags: string[]) => void;
  onClose: () => void;
  onError: (msg: string) => void;
}) {
  const [draft, setDraft] = useState<string[]>(initialTags);
  const [tags, setTags] = useState<TagCountItem[]>([]);
  const [bundles, setBundles] = useState<TagBundleItem[]>([]);
  const [manualLinks, setManualLinks] = useState<string[][]>([]);
  const [blacklist, setBlacklist] = useState<string[]>([]);
  const [related, setRelated] = useState<Record<string, string[]>>({});
  const [query, setQuery] = useState('');
  const [autoRelated, setAutoRelated] = useState(true);
  const [loading, setLoading] = useState(true);
  const [tab, setTab] = useState<'selected' | 'all'>(
    initialTags.length > 0 ? 'selected' : 'all',
  );

  useEffect(() => {
    let alive = true;
    void tgIndexTags(chatId)
      .then((res) => {
        if (!alive) return;
        setTags(res.tags || []);
        setBundles(res.bundles || []);
        setManualLinks(res.manual_links || []);
        setBlacklist(res.blacklist || []);
        setRelated(res.related || {});
      })
      .catch((e) => {
        if (alive) onError(errText(e));
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [chatId, onError]);

  const cloud = useMemo(
    () => buildTagCloud(tags, bundles, manualLinks, blacklist, query),
    [tags, bundles, manualLinks, blacklist, query],
  );

  const hasTag = (name: string) =>
    draft.some((t) => t.toLowerCase() === name.trim().toLowerCase());

  const addTags = (names: string[]) => {
    setDraft((prev) => {
      const seen = new Set(prev.map((t) => t.toLowerCase()));
      const out = [...prev];
      const push = (raw: string) => {
        const name = raw.trim().replace(/^#/, '').trim();
        if (!name) return;
        const key = name.toLowerCase();
        if (seen.has(key)) return;
        seen.add(key);
        out.push(name);
      };
      for (const n of names) push(n);
      if (autoRelated) {
        for (const n of names) {
          for (const r of relatedTagsOf(related, n)) push(r);
        }
      }
      return out;
    });
  };

  const removeTags = (names: string[]) => {
    const keys = new Set(names.map((n) => n.toLowerCase()));
    setDraft((prev) => prev.filter((t) => !keys.has(t.toLowerCase())));
  };

  const toggleGroup = (names: string[]) => {
    const all = names.every(hasTag);
    if (all) removeTags(names);
    else addTags(names);
  };

  return (
    <AppCenterModal
      open
      title={chatTitle ? `${chatTitle} · 选择标签` : '选择标签'}
      onClose={onClose}
      cardClassName="tg-modal tg-modal--wide"
      footer={
        <>
          <button
            type="button"
            className="tg-btn"
            disabled={draft.length === 0}
            onClick={() => setDraft([])}
          >
            清空
          </button>
          <button
            type="button"
            className="tg-btn tg-btn--primary"
            onClick={() => onApply(draft)}
          >
            完成（已选 {draft.length}）
          </button>
        </>
      }
    >
      <div className="tg-index-panel">
        <div className="tg-picker-tabs" role="tablist">
          <button
            type="button"
            role="tab"
            aria-selected={tab === 'selected'}
            className={`tg-picker-tab${tab === 'selected' ? ' is-active' : ''}`}
            onClick={() => setTab('selected')}
          >
            已选择标签{draft.length > 0 ? ` (${draft.length})` : ''}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === 'all'}
            className={`tg-picker-tab${tab === 'all' ? ' is-active' : ''}`}
            onClick={() => setTab('all')}
          >
            标签选择
          </button>
        </div>
        {tab === 'selected' ? (
          <div className="tg-picker-page">
            {draft.length > 0 ? (
              <>
                <p className="tg-muted">点击标签可移除，返回「标签选择」可继续添加</p>
                <div className="tg-picker-applied tg-picker-applied--page">
                  {draft.map((t) => (
                    <button
                      key={t.toLowerCase()}
                      type="button"
                      className="tg-tag tg-tag--selectable is-active"
                      title="点击移除"
                      onClick={() => removeTags([t])}
                    >
                      <span className="tg-tag__label">#{t}</span>
                      <span className="tg-tag__count">×</span>
                    </button>
                  ))}
                </div>
              </>
            ) : (
              <p className="tg-empty">尚未选择标签，切换到「标签选择」添加</p>
            )}
          </div>
        ) : (
          <div className="tg-picker-page">
            <div className="tg-search">
              <Search size={16} aria-hidden />
              <input
                value={query}
                placeholder="搜索标签"
                onChange={(e) => setQuery(e.target.value)}
              />
            </div>
            <label className="tg-switch-row">
              <span>选中标签时自动关联其共现标签</span>
              <input
                type="checkbox"
                checked={autoRelated}
                onChange={(e) => setAutoRelated(e.target.checked)}
              />
            </label>
            {loading ? (
              <p className="tg-empty">
                <LoaderCircle size={14} className="tg-spin" aria-hidden /> 加载索引标签…
              </p>
            ) : cloud.bundles.length === 0 && cloud.solos.length === 0 ? (
              <p className="tg-empty">暂无标签，请先扫描该群组索引</p>
            ) : (
              <div className="tg-tag-cloud">
                {cloud.bundles.map((b) => {
                  const names = b.tags.map((t) => t.tag);
                  const active = names.some(hasTag);
                  return (
                    <button
                      key={`bundle:${pillKey(names)}`}
                      type="button"
                      className={`tg-tag tg-tag--bundle tg-tag--selectable${
                        b.manual ? ' tg-tag--manual' : ''
                      }${active ? ' is-active' : ''}`}
                      onClick={() => toggleGroup(names)}
                    >
                      <span className="tg-tag__label">{names.join(' · ')}</span>
                      <span className="tg-tag__count">{b.count}</span>
                    </button>
                  );
                })}
                {cloud.solos.map((t) => {
                  const active = hasTag(t.tag);
                  return (
                    <button
                      key={`solo:${t.tag.toLowerCase()}`}
                      type="button"
                      className={`tg-tag tg-tag--selectable${active ? ' is-active' : ''}`}
                      onClick={() => toggleGroup([t.tag])}
                    >
                      <span className="tg-tag__label">{t.tag}</span>
                      <span className="tg-tag__count">{t.count}</span>
                    </button>
                  );
                })}
              </div>
            )}
          </div>
        )}
      </div>
    </AppCenterModal>
  );
}

/* ────────────────────────── 新建任务 ────────────────────────── */

function CreateTaskModal({
  preset,
  onClose,
  onCreated,
  onError,
}: {
  preset: TelegramChat | null;
  onClose: () => void;
  onCreated: () => void;
  onError: (msg: string) => void;
}) {
  const [chatTitleMap, setChatTitleMap] = useState<Record<string, string>>(
    preset ? { [String(preset.id)]: preset.title } : {},
  );
  const [selectedIds, setSelectedIds] = useState<string[]>(
    preset ? [String(preset.id)] : [],
  );
  const [chats, setChats] = useState<TelegramChat[]>([]);
  const [chatsLoading, setChatsLoading] = useState(true);
  const [chatQuery, setChatQuery] = useState('');
  const [mediaTypes, setMediaTypes] = useState<string[]>(
    MEDIA_OPTIONS.map((m) => m.id),
  );
  const [includeTags, setIncludeTags] = useState<string[]>([]);
  const [keywords, setKeywords] = useState('');
  const [maxMessages, setMaxMessages] = useState('');
  const [order, setOrder] = useState('added_first');
  const [concurrency, setConcurrency] = useState('2');
  const [delayMin, setDelayMin] = useState('0.5');
  const [delayMax, setDelayMax] = useState('0.5');
  const [testMode, setTestMode] = useState(false);
  const [testDuration, setTestDuration] = useState('10');
  const [downloadMode, setDownloadMode] = useState('sequential');
  const [autoStart, setAutoStart] = useState(true);
  const [startMsgId, setStartMsgId] = useState('');
  const [endMsgId, setEndMsgId] = useState('');
  const [startDate, setStartDate] = useState('');
  const [endDate, setEndDate] = useState('');
  const [formats, setFormats] = useState<Record<string, string>>({
    video: '',
    photo: '',
    document: '',
    audio: '',
  });
  const [minMB, setMinMB] = useState('');
  const [maxMB, setMaxMB] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [tagPickerOpen, setTagPickerOpen] = useState(false);

  useEffect(() => {
    let alive = true;
    void tgChats('')
      .then((res) => {
        if (!alive) return;
        const list = (res.chats || []).map((c) => ({
          ...c,
          id: Number(c.id),
        }));
        setChats(list);
        setChatTitleMap((prev) => {
          const next = { ...prev };
          for (const c of list) {
            if (!next[String(c.id)]) next[String(c.id)] = c.title;
          }
          return next;
        });
        if (res.ok === false && res.message) onError(res.message);
      })
      .catch(() => {
        /* ignore */
      })
      .finally(() => {
        if (alive) setChatsLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [onError]);

  useEffect(() => {
    let alive = true;
    void tgDefaults()
      .then((res) => {
        if (!alive) return;
        const s = res.settings || {};
        if (typeof s.download_delay_min === 'number') {
          setDelayMin(String(s.download_delay_min));
          setDelayMax(
            String(
              typeof s.download_delay_max === 'number'
                ? s.download_delay_max
                : s.download_delay_min,
            ),
          );
        }
        if (typeof s.test_mode === 'boolean') setTestMode(s.test_mode);
        if (typeof s.test_duration_sec === 'number') {
          setTestDuration(String(s.test_duration_sec));
        }
      })
      .catch(() => {
        /* ignore */
      });
    return () => {
      alive = false;
    };
  }, []);

  const visibleChats = useMemo(() => {
    const q = chatQuery.trim().toLowerCase();
    const list = q
      ? chats.filter(
          (c) =>
            c.title.toLowerCase().includes(q) ||
            (c.username || '').toLowerCase().includes(q),
        )
      : chats;
    return list.slice(0, 120);
  }, [chats, chatQuery]);

  const toggleMedia = (id: string) => {
    setMediaTypes((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id],
    );
  };

  const toggleChat = (id: string) => {
    setSelectedIds((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id],
    );
  };

  const isMonitor = downloadMode === 'monitor';

  async function submit() {
    if (selectedIds.length === 0) {
      onError('请至少选择一个群组');
      return;
    }
    if (!isMonitor && mediaTypes.length === 0) {
      onError('请至少勾选一种媒体类型');
      return;
    }
    setSubmitting(true);
    try {
      const mbToBytes = (v: string) =>
        v.trim() ? Math.max(0, Math.round(Number(v) * 1024 * 1024)) : 0;
      const parseFmt = (v: string) =>
        v
          .split(/[,，\s]+/)
          .map((x) => x.trim().replace(/^\./, ''))
          .filter(Boolean);
      const fmtObj: Record<string, string[]> = {};
      for (const [k, v] of Object.entries(formats)) {
        const arr = parseFmt(v);
        if (arr.length > 0) fmtObj[k] = arr;
      }
      const fileFormats = Object.keys(fmtObj).length > 0 ? fmtObj : [];
      const dMin = Math.max(0, Number(delayMin) || 0);
      const dMax = Math.max(dMin, Number(delayMax) || dMin);
      const payload: Record<string, unknown> = {
        media_types: isMonitor
          ? MEDIA_OPTIONS.map((m) => m.id)
          : mediaTypes,
        include_tags: isMonitor ? includeTags : [],
        caption_keywords: parseList(keywords),
        tag_match_mode: 'any',
        max_messages: maxMessages ? Number(maxMessages) : null,
        download_order: order,
        download_mode: downloadMode,
        concurrency: Math.max(1, Math.min(5, Number(concurrency) || 2)),
        delay_min: dMin,
        delay_max: dMax,
        start_message_id: startMsgId ? Number(startMsgId) : 0,
        end_message_id: endMsgId ? Number(endMsgId) : null,
        start_date: isMonitor ? null : startDate || null,
        end_date: isMonitor ? null : endDate || null,
        file_formats: fileFormats,
        min_file_bytes: mbToBytes(minMB),
        max_file_bytes: mbToBytes(maxMB),
        test_mode: testMode,
        test_duration_sec: Number(testDuration) || 10,
        auto_start: autoStart,
        folder_mode: 'tag',
        use_text_as_folder: true,
      };
      if (selectedIds.length === 1) {
        const cid = selectedIds[0];
        await tgCreateTask({
          ...payload,
          chat_id: cid,
          chat_title: chatTitleMap[cid] || '',
        });
      } else {
        await tgCreateTasksBatch({
          ...payload,
          chats: selectedIds.map((id) => ({
            chat_id: id,
            chat_title: chatTitleMap[id] || '',
          })),
        });
      }
      onCreated();
    } catch (e) {
      onError(errText(e));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <>
      <AppCenterModal
        open
        title="新建下载任务"
        onClose={() => {
          if (tagPickerOpen) {
            setTagPickerOpen(false);
            return;
          }
          onClose();
        }}
        cardClassName="tg-modal tg-modal--wide"
        footer={
          <>
            <button type="button" className="tg-btn" onClick={onClose}>
              取消
            </button>
            <button
              type="button"
              className="tg-btn tg-btn--primary"
              disabled={submitting}
              onClick={() => void submit()}
            >
              {submitting ? '创建中…' : autoStart ? '创建并开始' : '仅创建'}
            </button>
          </>
        }
      >
        <div className="tg-form">
          <div className="tg-field">
            <span>任务模式</span>
            <div className="tg-checks">
              {[
                ['sequential', '按时间顺序'],
                ['monitor', '监控模式'],
              ].map(([id, label]) => (
                <button
                  key={id}
                  type="button"
                  className={
                    downloadMode === id ? 'tg-check is-active' : 'tg-check'
                  }
                  onClick={() => setDownloadMode(id)}
                >
                  {label}
                </button>
              ))}
            </div>
            <span className="tg-muted">
              {isMonitor
                ? '监控模式对比本地索引与已下载文件，按标签/关键词补下差集（索引需先建立或自动扫描）'
                : '按群消息时间顺序扫描并下载媒体，目录按标签归类'}
            </span>
          </div>

          <div className="tg-field">
            <span>
              选择群组（已选 {selectedIds.length}，可多选）
            </span>
            <div className="tg-search">
              <Search size={15} aria-hidden />
              <input
                value={chatQuery}
                placeholder="搜索群组名称"
                onChange={(e) => setChatQuery(e.target.value)}
              />
            </div>
            <div className="tg-picker-list tg-chat-multilist">
              {chatsLoading ? (
                <p className="tg-empty">
                  <LoaderCircle size={14} className="tg-spin" aria-hidden />{' '}
                  正在读取群组…
                </p>
              ) : visibleChats.length === 0 ? (
                <p className="tg-empty">没有匹配的群组</p>
              ) : (
                visibleChats.map((c) => {
                  const id = String(c.id);
                  const checked = selectedIds.includes(id);
                  return (
                    <button
                      key={id}
                      type="button"
                      className={
                        checked ? 'tg-picker-item is-checked' : 'tg-picker-item'
                      }
                      onClick={() => toggleChat(id)}
                    >
                      <span className="tg-picker-item__name">{c.title}</span>
                      <span className="tg-picker-item__meta">
                        {c.username ? `@${c.username} · ` : ''}
                        {checked ? '已选' : '点击选择'}
                      </span>
                    </button>
                  );
                })
              )}
            </div>
          </div>

          {!isMonitor ? (
            <div className="tg-field">
              <span>媒体类型</span>
              <div className="tg-checks tg-media-types">
                {MEDIA_OPTIONS.map((m) => (
                  <button
                    key={m.id}
                    type="button"
                    className={
                      mediaTypes.includes(m.id) ? 'tg-check is-active' : 'tg-check'
                    }
                    onClick={() => toggleMedia(m.id)}
                  >
                    {m.label}
                  </button>
                ))}
              </div>
            </div>
          ) : null}

          {isMonitor ? (
            <div className="tg-field">
              <span>监控标签（可选，创建后也可调整）</span>
              <button
                type="button"
                className="tg-select-trigger"
                onClick={() => {
                  if (selectedIds.length !== 1) {
                    onError('请先只选择一个群组再选择标签');
                    return;
                  }
                  setTagPickerOpen(true);
                }}
              >
                <span
                  className={
                    includeTags.length > 0
                      ? 'tg-select-trigger__text'
                      : 'tg-select-trigger__text is-placeholder'
                  }
                >
                  {includeTags.length > 0
                    ? includeTags.map((t) => `#${t}`).join(' · ')
                    : '选择标签（留空先建索引）'}
                </span>
                <ChevronDown size={15} aria-hidden />
              </button>
            </div>
          ) : null}

          <div className="tg-form__row">
            <label className="tg-field">
              <span>文案关键词（逗号分隔，留空为全部）</span>
              <input
                value={keywords}
                placeholder="例如：自录"
                onChange={(e) => setKeywords(e.target.value)}
              />
            </label>
            <label className="tg-field">
              <span>最多下载条数</span>
              <input
                value={maxMessages}
                inputMode="numeric"
                placeholder="不限"
                onChange={(e) => setMaxMessages(e.target.value)}
              />
            </label>
          </div>

          {!isMonitor ? (
            <div className="tg-form__row">
              <label className="tg-field">
                <span>起始日期</span>
                <input
                  type="date"
                  value={startDate}
                  onChange={(e) => setStartDate(e.target.value)}
                />
              </label>
              <label className="tg-field">
                <span>结束日期</span>
                <input
                  type="date"
                  value={endDate}
                  onChange={(e) => setEndDate(e.target.value)}
                />
              </label>
            </div>
          ) : null}

          <div className="tg-form__row">
            <label className="tg-field">
              <span>最早消息 ID</span>
              <input
                value={startMsgId}
                inputMode="numeric"
                placeholder="不限"
                onChange={(e) => setStartMsgId(e.target.value)}
              />
            </label>
            <label className="tg-field">
              <span>最新消息 ID</span>
              <input
                value={endMsgId}
                inputMode="numeric"
                placeholder="不限"
                onChange={(e) => setEndMsgId(e.target.value)}
              />
            </label>
          </div>

          <div className="tg-field">
            <span>下载方向</span>
            <div className="tg-checks">
              {[
                ['added_first', '先入库先下载'],
                ['oldest_first', '从旧到新'],
                ['newest_first', '从最近往前'],
              ].map(([id, label]) => (
                <button
                  key={id}
                  type="button"
                  className={order === id ? 'tg-check is-active' : 'tg-check'}
                  onClick={() => setOrder(id)}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>

          <div className="tg-form__row">
            <label className="tg-field">
              <span>并发（1-5）</span>
              <input
                value={concurrency}
                inputMode="numeric"
                onChange={(e) => setConcurrency(e.target.value)}
              />
            </label>
            <label className="tg-field">
              <span>延迟最小（秒）</span>
              <input
                value={delayMin}
                inputMode="decimal"
                onChange={(e) => setDelayMin(e.target.value)}
              />
            </label>
            <label className="tg-field">
              <span>延迟最大（秒）</span>
              <input
                value={delayMax}
                inputMode="decimal"
                onChange={(e) => setDelayMax(e.target.value)}
              />
            </label>
          </div>

          <div className="tg-field">
            <span>按类型扩展名过滤（留空不限）</span>
            <div className="tg-form__row tg-format-grid">
              {(
                [
                  ['video', '视频 mp4,mkv'],
                  ['photo', '图片 jpg,png'],
                  ['document', '文档 pdf,zip'],
                  ['audio', '音频 mp3,m4a'],
                ] as Array<[string, string]>
              ).map(([key, ph]) => (
                <label key={key} className="tg-field">
                  <input
                    value={formats[key]}
                    placeholder={ph}
                    onChange={(e) =>
                      setFormats((prev) => ({ ...prev, [key]: e.target.value }))
                    }
                  />
                </label>
              ))}
            </div>
          </div>

          <div className="tg-form__row">
            <label className="tg-field">
              <span>最小 (MB)</span>
              <input
                value={minMB}
                inputMode="decimal"
                placeholder="不限"
                onChange={(e) => setMinMB(e.target.value)}
              />
            </label>
            <label className="tg-field">
              <span>最大 (MB)</span>
              <input
                value={maxMB}
                inputMode="decimal"
                placeholder="不限"
                onChange={(e) => setMaxMB(e.target.value)}
              />
            </label>
          </div>

          <div className="tg-form__row">
            <label className="tg-switch-row">
              <span>测试模式（不下载完整文件，约数秒后停止）</span>
              <input
                type="checkbox"
                checked={testMode}
                onChange={(e) => setTestMode(e.target.checked)}
              />
            </label>
            <label className="tg-field">
              <span>测试时长（秒）</span>
              <input
                value={testDuration}
                inputMode="numeric"
                disabled={!testMode}
                onChange={(e) => setTestDuration(e.target.value)}
              />
            </label>
          </div>

          <label className="tg-switch-row">
            <span>创建后自动开始</span>
            <input
              type="checkbox"
              checked={autoStart}
              onChange={(e) => setAutoStart(e.target.checked)}
            />
          </label>
        </div>
      </AppCenterModal>

      {tagPickerOpen && selectedIds.length === 1 ? (
        <TagPickerModal
          chatId={selectedIds[0]}
          chatTitle={chatTitleMap[selectedIds[0]] || ''}
          initialTags={includeTags}
          onApply={(tags) => {
            setIncludeTags(tags);
            setTagPickerOpen(false);
          }}
          onClose={() => setTagPickerOpen(false)}
          onError={onError}
        />
      ) : null}
    </>
  );
}

/* ────────────────────────── 任务设置 ────────────────────────── */

function TaskSettingsModal({
  task,
  onClose,
  onSaved,
  onError,
  onToast,
}: {
  task: TelegramTask;
  onClose: () => void;
  onSaved: () => void;
  onError: (msg: string) => void;
  onToast: (msg: string) => void;
}) {
  const [tagPickerOpen, setTagPickerOpen] = useState(false);
  const [reorganizing, setReorganizing] = useState(false);
  const [downloadMode, setDownloadMode] = useState(
    task.download_mode || 'sequential',
  );
  const [includeTags, setIncludeTags] = useState(
    (task.include_tags || []).join(','),
  );
  const [keywords, setKeywords] = useState(
    (task.caption_keywords || []).join(','),
  );
  const [mediaTypes, setMediaTypes] = useState<string[]>(
    task.media_types?.length
      ? task.media_types
      : MEDIA_OPTIONS.map((m) => m.id),
  );
  const [startMsgId, setStartMsgId] = useState('');
  const [endMsgId, setEndMsgId] = useState('');
  const [startDate, setStartDate] = useState('');
  const [endDate, setEndDate] = useState('');
  const [maxMessages, setMaxMessages] = useState('');
  const [fileFormats, setFileFormats] = useState('');
  const [fileFormatsObj, setFileFormatsObj] = useState<
    Record<string, string[]> | null
  >(null);
  const [minMB, setMinMB] = useState('');
  const [maxMB, setMaxMB] = useState('');
  const [order, setOrder] = useState(task.download_order || 'added_first');
  const [concurrency, setConcurrency] = useState(
    String(task.concurrency ?? 2),
  );
  const [delayMin, setDelayMin] = useState('0.5');
  const [delayMax, setDelayMax] = useState('0.5');
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    let alive = true;
    void Promise.all([
      tgTaskDetail(task.id),
    ])
      .then(([detail]) => {
        if (!alive || !detail) return;
        const t = detail;
        setStartMsgId(
          t.start_message_id ? String(t.start_message_id) : '',
        );
        setEndMsgId(t.end_message_id ? String(t.end_message_id) : '');
        setStartDate(t.start_date || '');
        setEndDate(t.end_date || '');
        setMaxMessages(t.max_messages ? String(t.max_messages) : '');
        setDownloadMode(t.download_mode || 'sequential');
        setIncludeTags((t.include_tags || []).join(','));
        setKeywords((t.caption_keywords || []).join(','));
        setMediaTypes(
          t.media_types?.length ? t.media_types : MEDIA_OPTIONS.map((m) => m.id),
        );
        setOrder(t.download_order || 'added_first');
        setConcurrency(String(t.concurrency ?? 2));
        setDelayMin(String(t.delay_min ?? 0.5));
        setDelayMax(String(t.delay_max ?? 0.5));
        if (Array.isArray(t.file_formats)) {
          setFileFormats((t.file_formats as string[]).join(','));
          setFileFormatsObj(null);
        } else if (t.file_formats && typeof t.file_formats === 'object') {
          const obj = t.file_formats as Record<string, string[]>;
          const flat = Array.from(
            new Set(
              Object.values(obj).flatMap((arr) =>
                Array.isArray(arr) ? arr : [],
              ),
            ),
          );
          setFileFormats(flat.join(','));
          setFileFormatsObj(obj);
        } else if (typeof t.file_formats === 'string') {
          setFileFormats(t.file_formats);
          setFileFormatsObj(null);
        } else {
          setFileFormats('');
          setFileFormatsObj(null);
        }
        setMinMB(
          t.min_file_bytes ? String(t.min_file_bytes / 1024 / 1024) : '',
        );
        setMaxMB(
          t.max_file_bytes ? String(t.max_file_bytes / 1024 / 1024) : '',
        );
      })
      .catch(() => {
        /* ignore */
      });
    return () => {
      alive = false;
    };
  }, [task.id]);

  async function reorganize() {
    if (reorganizing) return;
    setReorganizing(true);
    try {
      const res = await tgReorganizeLocal(task.id);
      onToast(res.message || '本地目录已整理');
    } catch (e) {
      onError(errText(e));
    } finally {
      setReorganizing(false);
    }
  }

  async function save() {
    setSubmitting(true);
    try {
      const mbToBytes = (v: string) =>
        v.trim() ? Math.max(0, Math.round(Number(v) * 1024 * 1024)) : 0;
      await tgUpdateTask(task.id, {
        download_mode: downloadMode,
        include_tags: parseList(includeTags),
        caption_keywords: parseList(keywords),
        tag_match_mode: 'any',
        media_types: mediaTypes,
        start_message_id: startMsgId ? Number(startMsgId) : 0,
        end_message_id: endMsgId ? Number(endMsgId) : null,
        start_date: startDate || null,
        end_date: endDate || null,
        max_messages: maxMessages ? Number(maxMessages) : null,
        file_formats: fileFormatsObj ?? parseList(fileFormats),
        min_file_bytes: mbToBytes(minMB),
        max_file_bytes: mbToBytes(maxMB),
        download_order: order,
        concurrency: Number(concurrency) || 2,
        delay_min: Number(delayMin) || 0,
        delay_max: Number(delayMax) || 0,
      });
      onSaved();
    } catch (e) {
      onError(errText(e));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <>
    <AppCenterModal
      open
      title={`任务设置 · ${task.chat_title || task.chat_id}`}
      onClose={onClose}
      cardClassName="tg-modal tg-modal--wide"
      footer={
        <>
          <button type="button" className="tg-btn" onClick={onClose}>
            取消
          </button>
          <button
            type="button"
            className="tg-btn tg-btn--primary"
            disabled={submitting}
            onClick={() => void save()}
          >
            {submitting ? '保存中…' : '保存设置'}
          </button>
        </>
      }
    >
      <div className="tg-settings">
        <section className="tg-group">
          <div className="tg-group__head">
            <span className="tg-group__title">下载模式</span>
            <span className="tg-group__desc">
              {downloadMode === 'monitor'
                ? '对比本地索引与已下载记录，持续补下新增命中'
                : '按群消息流顺序扫描并下载，目录按标签归类'}
            </span>
          </div>
          <div className="tg-checks tg-checks--fill">
            {[
              ['sequential', '时间顺序'],
              ['monitor', '监控本地索引'],
            ].map(([id, label]) => (
              <button
                key={id}
                type="button"
                className={downloadMode === id ? 'tg-check is-active' : 'tg-check'}
                onClick={() => setDownloadMode(id)}
              >
                {label}
              </button>
            ))}
          </div>
        </section>

        <section className="tg-group">
          <div className="tg-group__head">
            <span className="tg-group__title">过滤条件</span>
            <span className="tg-group__desc">留空表示不过滤</span>
          </div>
          <div className="tg-field">
            <span>标签过滤</span>
            <button
              type="button"
              className="tg-select-trigger"
              onClick={() => setTagPickerOpen(true)}
            >
              <span
                className={
                  parseList(includeTags).length > 0
                    ? 'tg-select-trigger__text'
                    : 'tg-select-trigger__text is-placeholder'
                }
              >
                {parseList(includeTags).length > 0
                  ? parseList(includeTags)
                      .map((t) => `#${t}`)
                      .join(' · ')
                  : '选择标签（留空不限）'}
              </span>
              <ChevronDown size={15} aria-hidden />
            </button>
          </div>
          <label className="tg-field">
            <span>文案关键词（逗号分隔）</span>
            <input
              value={keywords}
              placeholder="留空不限"
              onChange={(e) => setKeywords(e.target.value)}
            />
          </label>
          <div className="tg-field">
            <span>媒体类型</span>
            <div className="tg-checks tg-media-types">
              {MEDIA_OPTIONS.map((m) => (
                <button
                  key={m.id}
                  type="button"
                  className={
                    mediaTypes.includes(m.id) ? 'tg-check is-active' : 'tg-check'
                  }
                  onClick={() =>
                    setMediaTypes((prev) =>
                      prev.includes(m.id)
                        ? prev.filter((x) => x !== m.id)
                        : [...prev, m.id],
                    )
                  }
                >
                  {m.label}
                </button>
              ))}
            </div>
          </div>
          <div className="tg-grid tg-grid--2">
            <label className="tg-field">
              <span>起始消息 ID</span>
              <input
                value={startMsgId}
                inputMode="numeric"
                placeholder="不限"
                onChange={(e) => setStartMsgId(e.target.value)}
              />
            </label>
            <label className="tg-field">
              <span>结束消息 ID</span>
              <input
                value={endMsgId}
                inputMode="numeric"
                placeholder="不限"
                onChange={(e) => setEndMsgId(e.target.value)}
              />
            </label>
          </div>
          <div className="tg-grid tg-grid--2">
            <label className="tg-field">
              <span>起始日期</span>
              <input
                type="date"
                value={startDate}
                onChange={(e) => setStartDate(e.target.value)}
              />
            </label>
            <label className="tg-field">
              <span>结束日期</span>
              <input
                type="date"
                value={endDate}
                onChange={(e) => setEndDate(e.target.value)}
              />
            </label>
          </div>
          <div className="tg-grid tg-grid--2">
            <label className="tg-field">
              <span>文件扩展名</span>
              <input
                value={fileFormats}
                placeholder="例如：mp4,jpg"
                onChange={(e) => {
                  setFileFormats(e.target.value);
                  setFileFormatsObj(null);
                }}
              />
            </label>
            <label className="tg-field">
              <span>最多条数</span>
              <input
                value={maxMessages}
                inputMode="numeric"
                placeholder="不限"
                onChange={(e) => setMaxMessages(e.target.value)}
              />
            </label>
          </div>
          <div className="tg-grid tg-grid--2">
            <label className="tg-field">
              <span>最小大小（MB）</span>
              <input
                value={minMB}
                inputMode="decimal"
                placeholder="不限"
                onChange={(e) => setMinMB(e.target.value)}
              />
            </label>
            <label className="tg-field">
              <span>最大大小（MB）</span>
              <input
                value={maxMB}
                inputMode="decimal"
                placeholder="不限"
                onChange={(e) => setMaxMB(e.target.value)}
              />
            </label>
          </div>
        </section>

        <section className="tg-group">
          <div className="tg-group__head">
            <span className="tg-group__title">执行与限速</span>
          </div>
          <div className="tg-field">
            <span>下载顺序</span>
            <div className="tg-checks tg-checks--fill">
              {[
                ['added_first', '先入库先下'],
                ['oldest_first', '从旧到新'],
                ['newest_first', '从新到旧'],
              ].map(([id, label]) => (
                <button
                  key={id}
                  type="button"
                  className={order === id ? 'tg-check is-active' : 'tg-check'}
                  onClick={() => setOrder(id)}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>
          <div className="tg-grid tg-grid--3">
            <label className="tg-field">
              <span>并发数</span>
              <input
                value={concurrency}
                inputMode="numeric"
                onChange={(e) => setConcurrency(e.target.value)}
              />
            </label>
            <label className="tg-field">
              <span>最小间隔（秒）</span>
              <input
                value={delayMin}
                inputMode="decimal"
                onChange={(e) => setDelayMin(e.target.value)}
              />
            </label>
            <label className="tg-field">
              <span>最大间隔（秒）</span>
              <input
                value={delayMax}
                inputMode="decimal"
                onChange={(e) => setDelayMax(e.target.value)}
              />
            </label>
          </div>
        </section>

        <section className="tg-group tg-group--inline">
          <span className="tg-group__title">本地目录维护</span>
          <button
            type="button"
            className="tg-btn"
            disabled={reorganizing}
            onClick={() => void reorganize()}
          >
            <FolderOpen size={14} aria-hidden />{' '}
            {reorganizing ? '整理中…' : '整理本地目录'}
          </button>
        </section>
      </div>
    </AppCenterModal>
    {tagPickerOpen ? (
      <TagPickerModal
        chatId={task.chat_id}
        chatTitle={task.chat_title || task.chat_id}
        initialTags={parseList(includeTags)}
        onApply={(tags) => {
          setIncludeTags(tags.join(','));
          setTagPickerOpen(false);
        }}
        onClose={() => setTagPickerOpen(false)}
        onError={onError}
      />
    ) : null}
    </>
  );
}

/* ────────────────────────── 索引 ────────────────────────── */

function IndexPanel({
  chats,
  loading,
  onRefresh,
  onNewTask,
  showToast,
}: {
  chats: TelegramChat[];
  loading: boolean;
  onRefresh: () => void;
  onNewTask: (chat: TelegramChat) => void;
  showToast: (m: string) => void;
}) {
  const [metas, setMetas] = useState<Record<string, TelegramIndexMeta>>({});
  const [openChat, setOpenChat] = useState<TelegramChat | null>(null);
  const [tags, setTags] = useState<TagCountItem[]>([]);
  const [bundles, setBundles] = useState<TagBundleItem[]>([]);
  const [manualLinks, setManualLinks] = useState<string[][]>([]);
  const [tagBlacklist, setTagBlacklist] = useState<string[]>([]);
  const [linkMode, setLinkMode] = useState(false);
  const [linkPicked, setLinkPicked] = useState<
    Array<{ key: string; tags: string[] }>
  >([]);
  const [linkBusy, setLinkBusy] = useState(false);
  const [tagQuery, setTagQuery] = useState('');
  const [busy, setBusy] = useState('');
  const [commonChats, setCommonChats] = useState<TelegramChat[]>([]);
  const [pickerOpen, setPickerOpen] = useState(false);
  const [pickerQuery, setPickerQuery] = useState('');
  const [draftIds, setDraftIds] = useState<Set<string>>(new Set());
  const [query, setQuery] = useState('');
  const [commonLoaded, setCommonLoaded] = useState(false);
  const [coverages, setCoverages] = useState<Record<string, TelegramIndexCoverage>>(
    {},
  );
  const [previewTags, setPreviewTags] = useState<string[]>([]);
  const [previewItems, setPreviewItems] = useState<
    Array<{
      message_id?: number;
      media_type?: string | null;
      caption?: string;
      tags?: string[];
      msg_date?: string | null;
    }>
  >([]);
  const [previewTotal, setPreviewTotal] = useState(0);
  const [previewLoading, setPreviewLoading] = useState(false);
  const INDEX_ITEM_LIMIT = 30;

  const loadItems = useCallback(
    async (chatId: string, tags: string[], offset: number, append: boolean) => {
      setPreviewLoading(true);
      try {
        const res = await tgIndexItems(chatId, {
          tags,
          tagMatchMode: 'any',
          limit: INDEX_ITEM_LIMIT,
          offset,
        });
        const items = res.items || [];
        setPreviewItems((prev) => (append ? [...prev, ...items] : items));
        setPreviewTotal(Number(res.total || 0));
      } catch (e) {
        showToast(errText(e));
      } finally {
        setPreviewLoading(false);
      }
    },
    [showToast],
  );

  function togglePreview(chat: TelegramChat, tags: string[]) {
    const same =
      previewTags.length === tags.length &&
      previewTags.every((t, i) => t.toLowerCase() === tags[i].toLowerCase());
    if (same) {
      setPreviewTags([]);
      setPreviewItems([]);
      setPreviewTotal(0);
      return;
    }
    setPreviewTags(tags);
    setPreviewItems([]);
    setPreviewTotal(0);
    void loadItems(String(chat.id), tags, 0, false);
  }

  const loadMeta = useCallback(async (chat: TelegramChat) => {
    try {
      const m = await tgIndexMeta(String(chat.id));
      setMetas((prev) => ({ ...prev, [String(chat.id)]: m }));
    } catch {
      /* ignore */
    }
  }, []);

  const reloadCommon = useCallback(async () => {
    try {
      const res = await tgCommonChats();
      setCommonChats(res.chats || []);
    } catch {
      /* ignore */
    } finally {
      setCommonLoaded(true);
    }
  }, []);

  useEffect(() => {
    void reloadCommon();
  }, [reloadCommon]);

  useEffect(() => {
    if (!commonChats.length) return;
    const slice = commonChats.slice(0, 30);
    void Promise.all(slice.map((c) => loadMeta(c)));
  }, [commonChats, loadMeta]);

  const hasScanning = useMemo(
    () =>
      Object.values(metas).some((m) => m.scanning || m.status === 'scanning'),
    [metas],
  );

  useEffect(() => {
    if (!hasScanning) return;
    const timer = window.setInterval(() => {
      for (const c of commonChats) {
        const m = metas[String(c.id)];
        if (m?.scanning || m?.status === 'scanning') void loadMeta(c);
      }
    }, 3000);
    return () => window.clearInterval(timer);
  }, [hasScanning, commonChats, metas, loadMeta]);

  const visibleCommon = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return commonChats;
    return commonChats.filter(
      (c) =>
        c.title.toLowerCase().includes(q) ||
        (c.username || '').toLowerCase().includes(q),
    );
  }, [commonChats, query]);

  const pickerChats = useMemo(() => {
    const q = pickerQuery.trim().toLowerCase();
    const list = q
      ? chats.filter(
          (c) =>
            c.title.toLowerCase().includes(q) ||
            (c.username || '').toLowerCase().includes(q),
        )
      : chats;
    return list.slice(0, 100);
  }, [chats, pickerQuery]);

  function openPicker() {
    setDraftIds(new Set(commonChats.map((c) => String(c.id))));
    setPickerQuery('');
    setPickerOpen(true);
  }

  function toggleDraft(id: number) {
    const key = String(id);
    setDraftIds((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  }

  async function savePicker() {
    const picked = chats
      .filter((c) => draftIds.has(String(c.id)))
      .map((c) => ({
        id: c.id,
        title: c.title,
        username: c.username || '',
        kind: c.kind || '',
      }));
    try {
      const res = await tgSaveCommonChats(picked);
      setCommonChats(
        (res.chats || []).map((c) => ({ ...c, id: Number(c.id) })),
      );
      setPickerOpen(false);
      showToast('常用群组已保存');
    } catch (e) {
      showToast(errText(e));
    }
  }

  async function scan(chat: TelegramChat, full: boolean) {
    setBusy(`scan-${chat.id}`);
    try {
      await tgIndexScan(String(chat.id), {
        full,
        chat_title: chat.title,
      });
      showToast(full ? '已开始全量扫描' : '已开始增量扫描');
      await loadMeta(chat);
    } catch (e) {
      showToast(errText(e));
    } finally {
      setBusy('');
    }
  }

  async function stopScan(chat: TelegramChat) {
    try {
      await tgIndexStop(String(chat.id));
      showToast('已请求停止扫描');
    } catch (e) {
      showToast(errText(e));
    }
  }

  async function saveAuto(
    chat: TelegramChat,
    enabled: boolean,
    interval: number,
  ) {
    setBusy(`auto-${chat.id}`);
    try {
      const res = await tgIndexAutoScan(String(chat.id), {
        auto_incremental: enabled,
        auto_interval_min: interval,
        chat_title: chat.title,
      });
      setMetas((prev) => ({
        ...prev,
        [String(chat.id)]: {
          ...(prev[String(chat.id)] || { chat_id: String(chat.id) }),
          auto_incremental: res.auto_incremental,
          auto_interval_min: res.auto_interval_min,
        },
      }));
      showToast(enabled ? `已开启自动增量（${interval} 分钟）` : '已关闭自动增量');
    } catch (e) {
      showToast(errText(e));
    } finally {
      setBusy('');
    }
  }

  const AUTO_INTERVALS = [15, 30, 60, 180, 360, 720];

  async function checkCoverage(chat: TelegramChat) {
    setBusy(`cov-${chat.id}`);
    try {
      const res = await tgIndexOverview(String(chat.id));
      if (res.coverage) {
        setCoverages((prev) => ({
          ...prev,
          [String(chat.id)]: res.coverage || {},
        }));
      }
      const meta = res.meta;
      if (meta) {
        setMetas((prev) => ({ ...prev, [String(chat.id)]: meta }));
      }
    } catch (e) {
      showToast(errText(e));
    } finally {
      setBusy('');
    }
  }

  async function loadTagData(chat: TelegramChat) {
    const res = await tgIndexTags(String(chat.id));
    setTags(res.tags || []);
    setBundles(res.bundles || []);
    setManualLinks(res.manual_links || []);
    setTagBlacklist(res.blacklist || []);
  }

  async function openTags(chat: TelegramChat) {
    setOpenChat(chat);
    setTagQuery('');
    setLinkMode(false);
    setLinkPicked([]);
    setTags([]);
    setBundles([]);
    setManualLinks([]);
    setTagBlacklist([]);
    setPreviewTags([]);
    setPreviewItems([]);
    setPreviewTotal(0);
    try {
      const overview = await tgIndexOverview(String(chat.id));
      await loadTagData(chat);
      if (overview.coverage) {
        setCoverages((prev) => ({
          ...prev,
          [String(chat.id)]: overview.coverage || {},
        }));
      }
      const meta = overview.meta;
      if (meta) {
        setMetas((prev) => ({ ...prev, [String(chat.id)]: meta }));
      }
    } catch (e) {
      showToast(errText(e));
    }
  }

  function closeTags() {
    setOpenChat(null);
    setLinkMode(false);
    setLinkPicked([]);
    setPreviewTags([]);
    setPreviewItems([]);
    setPreviewTotal(0);
  }

  function toggleLinkPick(names: string[]) {
    const key = pillKey(names);
    if (linkPicked.some((p) => p.key === key)) {
      setLinkPicked((prev) => prev.filter((p) => p.key !== key));
      return;
    }
    if (linkPicked.length >= 2) {
      showToast('最多选择两组标签');
      return;
    }
    setLinkPicked((prev) => [...prev, { key, tags: names }]);
  }

  async function confirmManualLink() {
    if (!openChat || linkPicked.length !== 2 || linkBusy) return;
    const seen = new Set<string>();
    const union: string[] = [];
    for (const group of linkPicked) {
      for (const raw of group.tags) {
        const tag = raw.trim().replace(/^#/, '');
        const key = tag.toLowerCase();
        if (!tag || seen.has(key)) continue;
        seen.add(key);
        union.push(tag);
      }
    }
    if (union.length < 2) {
      showToast('无法关联');
      return;
    }
    setLinkBusy(true);
    try {
      const res = await tgAddTagLink(String(openChat.id), union);
      if (res.ok === false) {
        showToast(res.message || '关联失败');
        return;
      }
      setLinkMode(false);
      setLinkPicked([]);
      showToast('已关联两组标签');
      await loadTagData(openChat);
    } catch (e) {
      showToast(errText(e));
    } finally {
      setLinkBusy(false);
    }
  }

  async function removeManualLink(link: string[]) {
    if (!openChat || linkBusy) return;
    if (
      !window.confirm(
        `取消这组手动关联？\n${link.map((t) => `#${t}`).join(' ')}`,
      )
    ) {
      return;
    }
    setLinkBusy(true);
    try {
      const res = await tgDeleteTagLink(String(openChat.id), link);
      if (res.ok === false) {
        showToast(res.message || '解除失败');
        return;
      }
      showToast('已解除手动关联');
      await loadTagData(openChat);
    } catch (e) {
      showToast(errText(e));
    } finally {
      setLinkBusy(false);
    }
  }

  const tagCloud = useMemo(
    () => buildTagCloud(tags, bundles, manualLinks, tagBlacklist, tagQuery),
    [tags, bundles, manualLinks, tagBlacklist, tagQuery],
  );

  return (
    <section className="tg-section">
      <div className="tg-search">
        <Search size={16} aria-hidden />
        <input
          value={query}
          placeholder="搜索常用群组"
          onChange={(e) => setQuery(e.target.value)}
        />
        <button type="button" className="tg-btn" onClick={onRefresh}>
          <RefreshCw size={14} aria-hidden />
        </button>
      </div>
      <div className="tg-section__head">
        <div className="sht-section__label">常用群组</div>
        <div className="tg-section__actions">
          <span className="sht-section__count">{commonChats.length}</span>
          <button
            type="button"
            className="tg-btn tg-btn--primary"
            onClick={openPicker}
          >
            <Plus size={14} aria-hidden /> 添加常用群组
          </button>
        </div>
      </div>
      {loading && chats.length === 0 && !commonLoaded ? (
        <p className="tg-empty">
          <LoaderCircle size={16} className="tg-spin" aria-hidden /> 正在读取群组…
        </p>
      ) : commonChats.length === 0 ? (
        <p className="tg-empty">还没有常用群组，点击「添加常用群组」选择群组</p>
      ) : visibleCommon.length === 0 ? (
        <p className="tg-empty">没有匹配的常用群组</p>
      ) : (
        <div className="tg-chat-list">
          {visibleCommon.map((c) => {
            const m = metas[String(c.id)];
            const cov = coverages[String(c.id)];
            const scanning = m?.scanning || m?.status === 'scanning';
            const scanned = Boolean(
              m?.last_scan_at || (m?.scanned_count ?? 0) > 0 || (m?.media_count ?? 0) > 0,
            );
            const autoOn = Boolean(m?.auto_incremental);
            const interval = m?.auto_interval_min || 60;
            return (
              <div key={c.id} className="tg-chat-card">
                <div className="tg-chat-card__top">
                  <div className="tg-chat-card__info">
                    <div className="tg-chat-card__title-row">
                      <span className="tg-chat-card__name">{c.title}</span>
                      <div className="tg-chat-card__ops tg-chat-card__ops--auto">
                        <button
                          type="button"
                          className={autoOn ? 'tg-auto-toggle is-on' : 'tg-auto-toggle'}
                          disabled={busy !== ''}
                          title={autoOn ? '点击关闭自动增量' : '点击开启自动增量'}
                          onClick={() => void saveAuto(c, !autoOn, interval)}
                        >
                          <span className="tg-auto-toggle__dot" aria-hidden />
                          自动增量
                        </button>
                        {autoOn ? (
                          <button
                            type="button"
                            className="tg-btn tg-btn--ghost"
                            disabled={busy !== ''}
                            title="点击切换自动增量间隔"
                            onClick={() => {
                              const next =
                                AUTO_INTERVALS.find((x) => x > interval) ||
                                AUTO_INTERVALS[0];
                              void saveAuto(c, autoOn, next);
                            }}
                          >
                            {interval}分
                          </button>
                        ) : null}
                        <button
                          type="button"
                          className="tg-btn tg-btn--ghost"
                          disabled={busy !== ''}
                          title="核对本地索引与群最新消息的差距"
                          onClick={() => void checkCoverage(c)}
                        >
                          覆盖率
                        </button>
                      </div>
                    </div>
                    <span className="tg-chat-card__meta">
                      {c.username ? `@${c.username} · ` : ''}
                      {scanning
                        ? `扫描中 · 已扫 ${m?.scanned_count ?? 0} · 媒体 ${m?.media_count ?? 0}`
                        : scanned
                          ? `媒体 ${m?.media_count ?? 0}${
                              m?.last_scan_at
                                ? ` · 上次 ${m.last_scan_at.slice(0, 16).replace('T', ' ')}`
                                : ''
                            }`
                          : '未扫描'}
                    </span>
                  </div>
                  <div className="tg-chat-card__top-actions">
                    <div className="tg-chat-card__ops tg-chat-card__ops--main">
                      <button
                        type="button"
                        className="tg-btn"
                        disabled={busy !== '' || scanning}
                        onClick={() => void scan(c, false)}
                      >
                        增量
                      </button>
                      <button
                        type="button"
                        className="tg-btn"
                        disabled={busy !== '' || scanning}
                        onClick={() => void scan(c, true)}
                      >
                        全量
                      </button>
                      {scanning ? (
                        <button
                          type="button"
                          className="tg-btn tg-btn--danger"
                          onClick={() => void stopScan(c)}
                        >
                          停止
                        </button>
                      ) : null}
                      <button
                        type="button"
                        className="tg-btn"
                        onClick={() => void openTags(c)}
                      >
                        标签
                      </button>
                    </div>
                    <button
                      type="button"
                      className="tg-btn tg-btn--primary tg-chat-card__download"
                      onClick={() => onNewTask(c)}
                    >
                      下载
                    </button>
                  </div>
                </div>
                {cov ? (
                  <span className="tg-chat-card__coverage">
                    覆盖：已到 {cov.indexed_last ?? 0} / 群最新 {cov.chat_latest ?? 0}
                    {cov.behind ? ` · 落后 ${cov.behind}` : ''}
                    {cov.complete
                      ? ' · 完整'
                      : cov.action
                        ? ` · 建议 ${cov.action}`
                        : ''}
                  </span>
                ) : null}

              </div>
            );
          })}
        </div>
      )}

      <AppCenterModal
        open={Boolean(openChat)}
        title={openChat ? `${openChat.title} · 索引` : '索引'}
        onClose={closeTags}
        cardClassName="tg-modal tg-modal--wide"
      >
        <div className="tg-index-panel">
          <div className="tg-search">
            <Search size={16} aria-hidden />
            <input
              value={tagQuery}
              placeholder="搜索标签"
              onChange={(e) => setTagQuery(e.target.value)}
            />
          </div>
          {openChat
            ? (() => {
                const m = metas[String(openChat.id)];
                const cov = coverages[String(openChat.id)];
                return (
                  <div className="tg-chat-card__coverage">
                    {m?.scanning || m?.status === 'scanning'
                      ? `扫描中 · 已扫 ${m?.scanned_count ?? 0} · 媒体 ${m?.media_count ?? 0}`
                      : `扫描媒体 ${m?.media_count ?? 0} · 已到消息 ${
                          m?.last_message_id ?? 0
                        }`}
                    {cov
                      ? ` · 群最新 ${cov.chat_latest ?? 0}${
                          cov.behind ? ` · 落后 ${cov.behind}` : ''
                        } · ${cov.complete ? '完整' : '需补齐'}`
                      : ''}
                  </div>
                );
              })()
            : null}
          <div className="tg-index-toolbar">
            <span className="tg-muted">{tags.length} 个标签</span>
            <button
              type="button"
              className={linkMode ? 'tg-btn tg-btn--danger' : 'tg-btn'}
              onClick={() => {
                setLinkMode((v) => !v);
                setLinkPicked([]);
              }}
            >
              {linkMode ? '取消关联' : '手动关联标签'}
            </button>
          </div>
          {linkMode ? (
            <>
              <div className="tg-link-bar">
                <span className="tg-link-bar__summary">
                  {linkPicked.length === 0
                    ? '请选择两个标签组'
                    : linkPicked
                        .map((g) => g.tags.map((t) => `#${t}`).join(' '))
                        .join(' + ')}
                </span>
                <div className="tg-link-bar__ops">
                  <button
                    type="button"
                    className="tg-btn"
                    disabled={linkPicked.length === 0 || linkBusy}
                    onClick={() => setLinkPicked([])}
                  >
                    清空
                  </button>
                  <button
                    type="button"
                    className="tg-btn tg-btn--primary"
                    disabled={linkPicked.length !== 2 || linkBusy}
                    onClick={() => void confirmManualLink()}
                  >
                    关联
                  </button>
                </div>
              </div>
            </>
          ) : null}
          {manualLinks.length > 0 ? (
            <div className="tg-index-links">
              <div className="tg-index-links__head">
                <span className="sht-section__label">手动关联</span>
                <span className="sht-section__count">{manualLinks.length}</span>
              </div>
              {manualLinks.map((link) => {
                const key = link
                  .map((t) => t.toLowerCase())
                  .sort()
                  .join('|');
                return (
                  <div key={key} className="tg-link-row">
                    <span className="tg-tag tg-tag--bundle tg-tag--manual">
                      {link.map((t) => t.replace(/^#/, '')).join(' · ')}
                    </span>
                    <button
                      type="button"
                      className="tg-btn tg-btn--danger"
                      disabled={linkBusy}
                      onClick={() => void removeManualLink(link)}
                    >
                      解除
                    </button>
                  </div>
                );
              })}
            </div>
          ) : null}
          {tagCloud.bundles.length === 0 && tagCloud.solos.length === 0 ? (
            <p className="tg-empty">暂无标签，请先执行扫描</p>
          ) : (
            <div className="tg-tag-cloud">
              {tagCloud.bundles.map((b) => {
                const names = b.tags.map((t) => t.tag);
                const key = `bundle:${pillKey(names)}`;
                const previewActive =
                  !linkMode &&
                  previewTags.length === names.length &&
                  previewTags.every(
                    (t, i) => t.toLowerCase() === names[i].toLowerCase(),
                  );
                const active = linkMode
                  ? linkPicked.some((p) => p.key === pillKey(names))
                  : previewActive;
                const cls = `tg-tag tg-tag--bundle tg-tag--selectable${
                  b.manual ? ' tg-tag--manual' : ''
                }${active ? ' is-active' : ''}`;
                const content = (
                  <>
                    <span className="tg-tag__label">
                      {names.join(' · ')}
                    </span>
                    <span className="tg-tag__count">{b.count}</span>
                  </>
                );
                return (
                  <button
                    key={key}
                    type="button"
                    className={cls}
                    title={names.join(' · ')}
                    onClick={() => {
                      if (linkMode) toggleLinkPick(names);
                      else if (openChat) togglePreview(openChat, names);
                    }}
                  >
                    {content}
                  </button>
                );
              })}
              {tagCloud.solos.map((t) => {
                const key = `solo:${t.tag.toLowerCase()}`;
                const previewActive =
                  !linkMode &&
                  previewTags.length === 1 &&
                  previewTags[0].toLowerCase() === t.tag.toLowerCase();
                const active = linkMode
                  ? linkPicked.some((p) => p.key === pillKey([t.tag]))
                  : previewActive;
                const cls = `tg-tag tg-tag--selectable${
                  active ? ' is-active' : ''
                }`;
                const content = (
                  <>
                    <span className="tg-tag__label">{t.tag}</span>
                    <span className="tg-tag__count">{t.count}</span>
                  </>
                );
                return (
                  <button
                    key={key}
                    type="button"
                    className={cls}
                    onClick={() => {
                      if (linkMode) toggleLinkPick([t.tag]);
                      else if (openChat) togglePreview(openChat, [t.tag]);
                    }}
                  >
                    {content}
                  </button>
                );
              })}
            </div>
          )}
          {openChat && previewTags.length > 0 ? (
            <div className="tg-index-preview">
              <div className="tg-index-links__head">
                <span className="sht-section__label">
                  消息条目 · {previewTags.map((t) => `#${t}`).join(' ')}
                </span>
                <span className="sht-section__count">{previewTotal}</span>
              </div>
              {previewLoading && previewItems.length === 0 ? (
                <p className="tg-empty">
                  <LoaderCircle size={14} className="tg-spin" aria-hidden />{' '}
                  加载中…
                </p>
              ) : previewItems.length === 0 ? (
                <p className="tg-empty">暂无消息</p>
              ) : (
                <div className="tg-index-items">
                  {previewItems.map((it, idx) => {
                    const tags = it.tags || [];
                    const rest = (it.caption || '')
                      .replace(/#[^\s#@/\\<>:|?*【】\[\]（）()『』「」，。.;；!！?？、~～^"'“”‘’`]+/g, ' ')
                      .replace(/\s+/g, ' ')
                      .trim();
                    return (
                      <div
                        key={`${it.message_id ?? idx}`}
                        className="tg-index-item"
                      >
                        <div className="tg-index-item__meta">
                          消息 {it.message_id ?? '-'} · {it.media_type || '媒体'}
                          {it.msg_date ? ` · ${it.msg_date.slice(0, 19)}` : ''}
                        </div>
                        <div className="tg-index-item__body">
                          {tags.length > 0 ? (
                            <div className="tg-index-item__tags">
                              {tags.slice(0, 6).map((tg) => (
                                <span key={tg} className="tg-tag">
                                  {tg.replace(/^#/, '')}
                                </span>
                              ))}
                            </div>
                          ) : null}
                          <span className="tg-index-item__caption">
                            {rest || '（无文案）'}
                          </span>
                        </div>
                      </div>
                    );
                  })}
                  {previewItems.length < previewTotal ? (
                    <button
                      type="button"
                      className="tg-btn"
                      disabled={previewLoading}
                      onClick={() =>
                        void loadItems(
                          String(openChat.id),
                          previewTags,
                          previewItems.length,
                          true,
                        )
                      }
                    >
                      {previewLoading
                        ? '加载中…'
                        : `加载更多（${previewItems.length}/${previewTotal}）`}
                    </button>
                  ) : null}
                </div>
              )}
            </div>
          ) : null}
        </div>
      </AppCenterModal>

      <AppCenterModal
        open={pickerOpen}
        title="添加常用群组"
        onClose={() => setPickerOpen(false)}
        cardClassName="tg-modal tg-modal--wide"
        footer={
          <>
            <button
              type="button"
              className="tg-btn"
              onClick={() => setPickerOpen(false)}
            >
              取消
            </button>
            <button
              type="button"
              className="tg-btn tg-btn--primary"
              onClick={() => void savePicker()}
            >
              保存（已选 {draftIds.size}）
            </button>
          </>
        }
      >
        <div className="tg-index-panel">
          <div className="tg-search">
            <Search size={16} aria-hidden />
            <input
              value={pickerQuery}
              placeholder="搜索全部群组"
              onChange={(e) => setPickerQuery(e.target.value)}
            />
          </div>
          {loading && chats.length === 0 ? (
            <p className="tg-empty">
              <LoaderCircle size={16} className="tg-spin" aria-hidden /> 正在读取群组…
            </p>
          ) : pickerChats.length === 0 ? (
            <p className="tg-empty">没有匹配的群组</p>
          ) : (
            <div className="tg-picker-list">
              {pickerChats.map((c) => {
                const checked = draftIds.has(String(c.id));
                return (
                  <button
                    key={c.id}
                    type="button"
                    className={
                      checked ? 'tg-picker-item is-checked' : 'tg-picker-item'
                    }
                    onClick={() => toggleDraft(c.id)}
                  >
                    <span className="tg-picker-item__name">{c.title}</span>
                    <span className="tg-picker-item__meta">
                      {c.username ? `@${c.username} · ` : ''}
                      {checked ? '已选' : '点击添加'}
                    </span>
                  </button>
                );
              })}
            </div>
          )}
        </div>
      </AppCenterModal>
    </section>
  );
}

/* ────────────────────────── 设置 / 登录 ────────────────────────── */

function SettingsPanel({
  status,
  onStatus,
  showToast,
  onConnected,
}: {
  status: TelegramStatus | null;
  onStatus: (s: TelegramStatus) => void;
  showToast: (m: string) => void;
  onConnected: () => void;
}) {
  const [apiId, setApiId] = useState('');
  const [apiHash, setApiHash] = useState('');
  const [phone, setPhone] = useState('');
  const [code, setCode] = useState('');
  const [password2fa, setPassword2fa] = useState('');
  const [step, setStep] = useState<'idle' | 'code' | '2fa'>('idle');
  const [hint, setHint] = useState('');
  const [busy, setBusy] = useState('');
  const [runtime, setRuntime] = useState<Record<string, unknown>>({});
  const [blacklist, setBlacklist] = useState<string[]>([]);
  const [newBlackTag, setNewBlackTag] = useState('');
  const [settingsTab, setSettingsTab] = useState<'account' | 'runtime' | 'blacklist'>(
    'account',
  );
  const settingsTabs: Array<['account' | 'runtime' | 'blacklist', string]> = [
    ['account', 'Telegram 账号'],
    ['runtime', '运行设置'],
    ['blacklist', '标签目录黑名单'],
  ];
  const settingsTabIndex = settingsTabs.findIndex(([id]) => id === settingsTab);

  const authorized = Boolean(status?.authorized && status?.connected);

  const loadExtras = useCallback(async () => {
    try {
      const rt = await tgRuntime();
      setRuntime(rt);
      if (typeof rt.notify_webhook === 'string') {
        // 仅回填运行参数；登录凭据不回填
      }
      const bl = await tgBlacklist();
      setBlacklist(bl.tags || []);
    } catch {
      /* ignore */
    }
  }, []);

  useEffect(() => {
    void loadExtras();
  }, [loadExtras]);

  async function testConn() {
    setBusy('test');
    try {
      const res = (await tgTestConnection()) as {
        ok?: boolean;
        message?: string;
      };
      showToast(res.message || (res.ok ? '连接成功' : '连接失败'));
    } catch (e) {
      showToast(errText(e));
    } finally {
      setBusy('');
    }
  }

  async function reconnect() {
    setBusy('reconnect');
    try {
      const res = (await tgReconnect()) as {
        ok?: boolean;
        message?: string;
        status?: TelegramStatus;
      };
      if (res.status) onStatus(res.status);
      showToast(res.ok ? '已重新连接' : res.message || '连接失败');
      if (res.ok) onConnected();
    } catch (e) {
      showToast(errText(e));
    } finally {
      setBusy('');
    }
  }

  async function sendCode() {
    if (!phone.trim()) {
      showToast('请填写手机号（国际区号格式）');
      return;
    }
    setBusy('code');
    try {
      const res = (await tgSendCode({
        phone: phone.trim(),
        api_id: apiId ? Number(apiId) : undefined,
        api_hash: apiHash || undefined,
      })) as { ok?: boolean; status?: string; code?: string; message?: string };
      if (res.ok === false) {
        showToast(res.message || '发送验证码失败');
        return;
      }
      if (res.status === 'already_authorized') {
        showToast('该会话已登录');
        onConnected();
        return;
      }
      setStep('code');
      showToast('验证码已发送');
    } catch (e) {
      showToast(errText(e));
    } finally {
      setBusy('');
    }
  }

  async function submitCode() {
    if (!code.trim()) {
      showToast('请输入验证码');
      return;
    }
    setBusy('signin');
    try {
      const res = (await tgSignIn(code.trim())) as {
        ok?: boolean;
        need_2fa?: boolean;
        hint?: string | null;
        message?: string;
        authorized?: boolean;
        user?: TelegramStatus['user'];
      };
      if (res.need_2fa) {
        setStep('2fa');
        setHint(res.hint || '');
        showToast(res.message || '该账号启用了两步验证');
        return;
      }
      if (res.ok === false) {
        showToast(res.message || '登录失败');
        return;
      }
      const st = await tgStatus();
      onStatus(st);
      setStep('idle');
      showToast('Telegram 登录成功');
      onConnected();
    } catch (e) {
      showToast(errText(e));
    } finally {
      setBusy('');
    }
  }

  async function submit2fa() {
    if (!password2fa) {
      showToast('请输入两步验证密码');
      return;
    }
    setBusy('2fa');
    try {
      const res = (await tgTwoFa(password2fa)) as {
        ok?: boolean;
        message?: string;
      };
      if (res.ok === false) {
        showToast(res.message || '验证失败');
        return;
      }
      const st = await tgStatus();
      onStatus(st);
      setStep('idle');
      setPassword2fa('');
      showToast('登录成功');
      onConnected();
    } catch (e) {
      showToast(errText(e));
    } finally {
      setBusy('');
    }
  }

  async function logout() {
    if (!window.confirm('退出当前 Telegram 登录会话？')) return;
    setBusy('logout');
    try {
      await tgLogout();
      setStep('idle');
      onStatus(await tgStatus());
      showToast('已退出 Telegram');
    } catch (e) {
      showToast(errText(e));
    } finally {
      setBusy('');
    }
  }

  async function saveRuntime() {
    setBusy('runtime');
    try {
      const next = (await tgPutRuntime({
        max_parallel_chats: Number(runtime.max_parallel_chats) || 1,
        failed_retry_interval_sec: Number(runtime.failed_retry_interval_sec) || 900,
        monitor_heartbeat_sec: Number(runtime.monitor_heartbeat_sec) || 600,
        max_flood_wait: Number(runtime.max_flood_wait) || 1800,
        temp_cleanup_interval_sec: Number(runtime.temp_cleanup_interval_sec) || 7200,
        notify_enabled: Boolean(runtime.notify_enabled),
        notify_webhook: String(runtime.notify_webhook || ''),
      })) as Record<string, unknown>;
      setRuntime(next);
      showToast('运行设置已保存');
    } catch (e) {
      showToast(errText(e));
    } finally {
      setBusy('');
    }
  }

  async function addBlack() {
    const tag = newBlackTag.trim().replace(/^#/, '');
    if (!tag) return;
    try {
      const res = (await tgAddBlacklist(tag)) as {
        ok?: boolean;
        tags?: string[];
        message?: string;
      };
      if (res.ok === false) {
        showToast(res.message || '添加失败');
        return;
      }
      setBlacklist(res.tags || []);
      setNewBlackTag('');
    } catch (e) {
      showToast(errText(e));
    }
  }

  async function removeBlack(tag: string) {
    try {
      const res = (await tgDeleteBlacklist(tag)) as { tags?: string[] };
      setBlacklist(res.tags || []);
    } catch (e) {
      showToast(errText(e));
    }
  }

  async function resetBlack() {
    try {
      const res = (await tgResetBlacklist()) as { tags?: string[] };
      setBlacklist(res.tags || []);
      showToast('已恢复默认黑名单');
    } catch (e) {
      showToast(errText(e));
    }
  }

  return (
    <section className="tg-section tg-settings">
      <div className="tg-subtabs" role="tablist" aria-label="Telegram 设置">
        <span
          className="tg-subtabs__thumb"
          style={{ transform: `translateX(${settingsTabIndex * 100}%)` }}
          aria-hidden
        />
        {settingsTabs.map(([id, label]) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={settingsTab === id}
            className={
              settingsTab === id ? 'tg-subtabs__btn is-active' : 'tg-subtabs__btn'
            }
            onClick={() => setSettingsTab(id)}
          >
            {label}
          </button>
        ))}
      </div>

      {settingsTab === 'account' ? (
      <div className="tg-card">
        {authorized ? (
          <div className="tg-account">
            <div className="tg-account__main">
              <strong>
                {status?.user?.full_name ||
                  [status?.user?.first_name, status?.user?.last_name]
                    .filter(Boolean)
                    .join(' ') ||
                  status?.user?.username ||
                  'Telegram 账号'}
              </strong>
              <span>
                {status?.user?.username ? `@${status.user.username}` : ''}
                {status?.user?.phone ? ` · ${status.user.phone}` : ''}
              </span>
            </div>
            <div className="tg-account__ops">
              <button
                type="button"
                className="tg-btn"
                disabled={busy !== ''}
                onClick={() => void reconnect()}
              >
                <RotateCcw size={14} aria-hidden /> 重连
              </button>
              <button
                type="button"
                className="tg-btn tg-btn--danger"
                disabled={busy !== ''}
                onClick={() => void logout()}
              >
                退出登录
              </button>
            </div>
          </div>
        ) : (
          <div className="tg-form">
            <div className="tg-form__row">
              <label className="tg-field">
                <span>API_ID</span>
                <input
                  value={apiId}
                  inputMode="numeric"
                  placeholder="来自 my.telegram.org"
                  onChange={(e) => setApiId(e.target.value)}
                />
              </label>
              <label className="tg-field">
                <span>API_HASH</span>
                <input
                  value={apiHash}
                  autoCapitalize="off"
                  autoCorrect="off"
                  spellCheck={false}
                  placeholder="API Hash"
                  onChange={(e) => setApiHash(e.target.value)}
                />
              </label>
            </div>
            <label className="tg-field">
              <span>手机号（含国际区号）</span>
              <input
                value={phone}
                inputMode="tel"
                placeholder="+8613800000000"
                onChange={(e) => setPhone(e.target.value)}
              />
            </label>
            {step === 'idle' ? (
              <button
                type="button"
                className="tg-btn tg-btn--primary tg-btn--block"
                disabled={busy !== ''}
                onClick={() => void sendCode()}
              >
                {busy === 'code' ? '发送中…' : '发送验证码'}
              </button>
            ) : null}
            {step === 'code' ? (
              <div className="tg-form__row">
                <label className="tg-field">
                  <span>登录验证码</span>
                  <input
                    value={code}
                    inputMode="numeric"
                    autoComplete="one-time-code"
                    onChange={(e) => setCode(e.target.value)}
                  />
                </label>
                <button
                  type="button"
                  className="tg-btn tg-btn--primary"
                  disabled={busy !== ''}
                  onClick={() => void submitCode()}
                >
                  {busy === 'signin' ? '验证中…' : '确认登录'}
                </button>
              </div>
            ) : null}
            {step === '2fa' ? (
              <div className="tg-form__row">
                <label className="tg-field">
                  <span>两步验证密码{hint ? `（提示：${hint}）` : ''}</span>
                  <input
                    type="password"
                    value={password2fa}
                    onChange={(e) => setPassword2fa(e.target.value)}
                  />
                </label>
                <button
                  type="button"
                  className="tg-btn tg-btn--primary"
                  disabled={busy !== ''}
                  onClick={() => void submit2fa()}
                >
                  {busy === '2fa' ? '验证中…' : '提交密码'}
                </button>
              </div>
            ) : null}
            <div className="tg-inline">
              <button
                type="button"
                className="tg-btn"
                disabled={busy !== ''}
                onClick={() => void reconnect()}
              >
                <ShieldCheck size={14} aria-hidden /> 使用已保存会话重新连接
              </button>
              <button
                type="button"
                className="tg-btn"
                disabled={busy !== ''}
                onClick={() => void testConn()}
              >
                <Wifi size={14} aria-hidden /> 测试连接
              </button>
            </div>
          </div>
        )}
      </div>
      ) : null}

      {settingsTab === 'runtime' ? (
      <div className="tg-card">
        <div className="tg-form">
          <div className="tg-form__row">
            <label className="tg-field">
              <span>群组并行上限</span>
              <input
                value={String(runtime.max_parallel_chats ?? 1)}
                inputMode="numeric"
                onChange={(e) =>
                  setRuntime((p) => ({ ...p, max_parallel_chats: e.target.value }))
                }
              />
            </label>
            <label className="tg-field">
              <span>FloodWait 最长等待（秒）</span>
              <input
                value={String(runtime.max_flood_wait ?? 1800)}
                inputMode="numeric"
                onChange={(e) =>
                  setRuntime((p) => ({ ...p, max_flood_wait: e.target.value }))
                }
              />
            </label>
          </div>
          <div className="tg-form__row">
            <label className="tg-field">
              <span>失败重试间隔（秒）</span>
              <input
                value={String(runtime.failed_retry_interval_sec ?? 900)}
                inputMode="numeric"
                onChange={(e) =>
                  setRuntime((p) => ({
                    ...p,
                    failed_retry_interval_sec: e.target.value,
                  }))
                }
              />
            </label>
            <label className="tg-field">
              <span>监控心跳（秒）</span>
              <input
                value={String(runtime.monitor_heartbeat_sec ?? 600)}
                inputMode="numeric"
                onChange={(e) =>
                  setRuntime((p) => ({
                    ...p,
                    monitor_heartbeat_sec: e.target.value,
                  }))
                }
              />
            </label>
          </div>
          <div className="tg-form__row">
            <label className="tg-field">
              <span>临时目录自动清理间隔（秒）</span>
              <input
                value={String(runtime.temp_cleanup_interval_sec ?? 7200)}
                inputMode="numeric"
                onChange={(e) =>
                  setRuntime((p) => ({
                    ...p,
                    temp_cleanup_interval_sec: e.target.value,
                  }))
                }
              />
            </label>
          </div>
          <label className="tg-switch-row">
            <span>启用任务完成/失败/限流 Webhook 通知</span>
            <input
              type="checkbox"
              checked={Boolean(runtime.notify_enabled)}
              onChange={(e) =>
                setRuntime((p) => ({
                  ...p,
                  notify_enabled: e.target.checked,
                }))
              }
            />
          </label>
          <label className="tg-field">
            <span>通知 Webhook 地址</span>
            <input
              value={String(runtime.notify_webhook ?? '')}
              placeholder="https://...（启用通知后必填）"
              onChange={(e) =>
                setRuntime((p) => ({
                  ...p,
                  notify_webhook: e.target.value,
                }))
              }
            />
          </label>
          <button
            type="button"
            className="tg-btn tg-btn--primary"
            disabled={busy !== ''}
            onClick={() => void saveRuntime()}
          >
            {busy === 'runtime' ? '保存中…' : '保存运行设置'}
          </button>
        </div>
      </div>
      ) : null}

      {settingsTab === 'blacklist' ? (
      <div className="tg-card tg-card--fill">
        <div className="tg-muted">这些标签不参与建夹与关联</div>
        <div className="tg-inline">
          <input
            value={newBlackTag}
            placeholder="输入标签名"
            onChange={(e) => setNewBlackTag(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') void addBlack();
            }}
          />
          <button
            type="button"
            className="tg-btn tg-btn--primary"
            onClick={() => void addBlack()}
          >
            添加
          </button>
          <button
            type="button"
            className="tg-btn"
            onClick={() => void resetBlack()}
          >
            恢复默认
          </button>
        </div>
        <div className="tg-tag-cloud tg-tag-cloud--manage">
          {blacklist.map((tag) => (
            <button
              key={tag}
              type="button"
              className="tg-tag"
              title="点击移除"
              onClick={() => void removeBlack(tag)}
            >
              #{tag}
              <span>×</span>
            </button>
          ))}
        </div>
      </div>
      ) : null}
    </section>
  );
}
