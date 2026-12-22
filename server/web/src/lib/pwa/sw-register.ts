/** 注册 PWA Service Worker（仅正式壳；开发 / iframe 跳过以免 InvalidStateError）。 */
export function registerServiceWorker() {
  if (typeof window === 'undefined') return;
  if (!('serviceWorker' in navigator)) return;
  // Next/Turbopack HMR、Cursor 预览 iframe 下 getRegistration 常抛 InvalidStateError
  if (process.env.NODE_ENV !== 'production') return;
  if (window.top !== window) return;
  if (!window.isSecureContext) return;

  const ignore = () => undefined;
  // 旧页面仍在跑旧 JS chunk 时，新 SW 接管会导致懒加载资源 404；仅在已有旧控制器时自动刷新一次
  const hadController = Boolean(navigator.serviceWorker.controller);
  let refreshing = false;
  navigator.serviceWorker.addEventListener('controllerchange', () => {
    if (!hadController || refreshing) return;
    refreshing = true;
    window.location.reload();
  });

  const kickUpdate = () => {
    try {
      if (document.visibilityState !== 'visible') return;
      if (document.readyState === 'loading') return;
      void navigator.serviceWorker.getRegistration().then((reg) => {
        void reg?.update().catch(ignore);
      }, ignore);
    } catch {
      /* document 卸载/无效态 */
    }
  };

  const doRegister = () => {
    try {
      void navigator.serviceWorker
        .register('/sw.js')
        .then((reg) => {
          console.log('SW registered:', reg.scope);
          void reg.update().catch(ignore);
        }, ignore);
    } catch {
      /* ignore */
    }
  };

  if (document.readyState === 'complete') {
    doRegister();
  } else {
    window.addEventListener('load', doRegister, { once: true });
  }

  // 回前台时检查新 SW（iOS PWA 否则会一直钉旧缓存策略）
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') kickUpdate();
  });
  window.addEventListener('pageshow', kickUpdate);
}
