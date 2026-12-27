import type { P115PanelTab } from './p115PanelCache';

/** 跨 Tab 打开设置子页的意图事件（主 Tab 常驻挂载，直接派发事件即可） */
export const SETTINGS_INTENT_EVENT = 'nextweb:settings-intent';

export type SettingsIntent = {
  panel: 'p115';
  /** 打开 115 面板时指定的页签（如快捷「解压」直达 extract） */
  p115Tab?: P115PanelTab;
};

export function requestSettingsIntent(intent: SettingsIntent): void {
  if (typeof window === 'undefined') return;
  window.dispatchEvent(
    new CustomEvent<SettingsIntent>(SETTINGS_INTENT_EVENT, { detail: intent }),
  );
}
