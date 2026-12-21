/**
 * 首帧前写入壳层标记。
 *
 * - `data-shell` / `data-standalone`：样式分支用
 * - `--app-height`：**首帧就用实测可视高度**，不写 100vh。
 *   iOS 26 PWA 的 100vh 比可视区高，会把底部导航栏 / 登录按钮推出屏幕。
 */
export const SHELL_BOOT_SCRIPT = `(function(){try{var d=document.documentElement;var alone=window.matchMedia("(display-mode: standalone)").matches||!!(navigator.standalone);var narrow=window.matchMedia("(max-width: 480px)").matches;var dark=window.matchMedia("(prefers-color-scheme: dark)").matches;d.dataset.shell=(alone||narrow)?"native":"browser";d.dataset.standalone=alone?"1":"0";d.dataset.theme=dark?"dark":"light";d.style.colorScheme=dark?"dark":"light";var vv=window.visualViewport;var h=Math.round((vv&&vv.height)||window.innerHeight||0);if(h>0){d.style.setProperty("--app-height","min("+h+"px, 100dvh)");}if(dark){d.style.backgroundColor="#000000";}else{d.style.backgroundColor="#f2f2f7";}}catch(e){document.documentElement.dataset.shell="native";}})();`;
