'use client';

import {
  createContext,
  useContext,
  useCallback,
  useRef,
  useState,
  useEffect,
  useSyncExternalStore,
  type ReactNode,
} from 'react';
import { unlockPinnedPage, pinDocumentScroll } from '@/lib/iosKeyboard';
import {
  initNavDepth,
  makeHref,
  NAV_EVENT,
  navPush,
  tabFromHash,
} from './nav/urlNav';

/**
 * 主 Tab：搜索 / 影视 / 片商 / Telegram / 更多
 * 末尾保留 /drama 仅为兼容历史类型引用（短剧入口已下线，页面不再挂载）。
 */
export const TAB_ROUTES = ['/', '/media', '/makers', '/telegram', '/settings', '/drama'] as const;
export type TabRoute = (typeof TAB_ROUTES)[number];

function readTabFromLocation(): TabRoute | null {
  if (typeof window === 'undefined') return null;
  const path = window.location.pathname;
  if (TAB_ROUTES.includes(path as TabRoute) && path !== '/') {
    return path as TabRoute;
  }
  if (window.location.hash) return tabFromHash(window.location.hash);
  return '/';
}

interface TabContextValue {
  activeTab: TabRoute;
  /** 当前 Tab 索引（指示条 / 轨道位移） */
  scrollProgress: number;
  scrollToTab: (tab: TabRoute, opts?: { reset?: boolean }) => void;
  /** 再次点击当前 Tab：子页应回到 Hub */
  tabReselect: number;
  /** 最近一次通过导航栏要求重置的 Tab（配合 tabReselect 使用，避免串台） */
  reselectTab: TabRoute | null;
}

function subscribeTabLocation(onChange: () => void) {
  window.addEventListener('hashchange', onChange);
  window.addEventListener('popstate', onChange);
  window.addEventListener(NAV_EVENT, onChange);
  return () => {
    window.removeEventListener('hashchange', onChange);
    window.removeEventListener('popstate', onChange);
    window.removeEventListener(NAV_EVENT, onChange);
  };
}

const TabCtx = createContext<TabContextValue | null>(null);

export function useTabNavigation() {
  return useContext(TabCtx);
}

export function TabProvider({ children }: { children: ReactNode }) {
  /** 水合前的服务端快照固定为 null，水合后自动换成真实 hash/path */
  const locatedTab = useSyncExternalStore(
    subscribeTabLocation,
    readTabFromLocation,
    () => null,
  );
  const [tabReselect, setTabReselect] = useState(0);
  const [reselectTab, setReselectTab] = useState<TabRoute | null>(null);
  /** 地址栏即 Tab 真相：返回 / 前进跨 Tab 时自动跟随 */
  const activeTab = locatedTab ?? '/';
  const scrollProgress = TAB_ROUTES.indexOf(activeTab);
  const activeTabRef = useRef<TabRoute>(activeTab);

  useEffect(() => {
    activeTabRef.current = activeTab;
  }, [activeTab]);

  useEffect(() => {
    initNavDepth();
  }, []);

  const prepareTabSwitch = useCallback(() => {
    const root = document.documentElement;
    const active = document.activeElement;
    if (active instanceof HTMLElement) {
      try {
        active.blur();
      } catch {
        /* ignore */
      }
    }
    root.dataset.keyboard = '0';
    root.style.setProperty('--keyboard-inset', '0px');
    root.style.setProperty('--form-keyboard-inset', '0px');
    root.style.setProperty('--form-lift', '0px');
    delete root.dataset.formKeyboard;
    delete root.dataset.pageLock;
    delete root.dataset.scrollLock;
    try {
      unlockPinnedPage();
      pinDocumentScroll();
    } catch {
      /* ignore */
    }
  }, []);

  const scrollToTab = useCallback(
    (tab: TabRoute, opts?: { reset?: boolean }) => {
      const index = TAB_ROUTES.indexOf(tab);
      if (index === -1) return;

      prepareTabSwitch();

      // 再次点击当前 Tab 才回到对应主页面（通知子页回到 Hub）；
      // 切换到其他 Tab 时保留其上次浏览位置；
      // 程序化跳转（如影视/片商「搜索」跳首页结果页）传 reset:false，避免把目标页状态重置掉
      const isSameTab = tab === activeTabRef.current;
      if (opts?.reset !== false && isSameTab) {
        setReselectTab(tab);
        setTabReselect((n) => n + 1);
      }
      if (isSameTab) return;

      // 压一层历史：系统返回可以回到上一个浏览页面；
      // navPush 会触发 NAV_EVENT，activeTab 随地址栏更新。
      navPush(tab === '/' ? '/' : makeHref(tab));
    },
    [prepareTabSwitch],
  );

  return (
    <TabCtx.Provider
      value={{
        activeTab,
        scrollProgress,
        scrollToTab,
        tabReselect,
        reselectTab,
      }}
    >
      {children}
    </TabCtx.Provider>
  );
}
