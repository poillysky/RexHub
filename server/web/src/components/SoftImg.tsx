'use client';

import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ImgHTMLAttributes,
  type SyntheticEvent,
} from 'react';

type SoftImgProps = Omit<ImgHTMLAttributes<HTMLImageElement>, 'onError' | 'onLoad'> & {
  /** 加载成功前保持透明，避免破图图标闪一下；自动重试耗尽后才回调 */
  onError?: (e?: SyntheticEvent<HTMLImageElement>) => void;
  onLoad?: (e: SyntheticEvent<HTMLImageElement>) => void;
};

/** 会话内已成功加载过的图片地址：再次挂载同一张图时直接显示，避免重新淡入一次 */
const loadedUrls = new Set<string>();
const LOADED_URLS_MAX = 600;

/** 失败自动重试：先快速补拉几次，仍未成功再降频兜底，避免瞬时 502 / 超时把图片永久留黑 */
const FAST_RETRY_DELAYS = [600, 1500, 3000];
const SLOW_RETRY_DELAY_MS = 15000;

function rememberLoaded(url: string) {
  if (!url) return;
  if (loadedUrls.size >= LOADED_URLS_MAX) loadedUrls.clear();
  loadedUrls.add(url);
}

/** 重试请求带缓存击穿参数，确保浏览器重新发起完整请求 */
function withRetryParam(url: string, attempt: number): string {
  if (attempt <= 0) return url;
  return `${url}${url.includes('?') ? '&' : '?'}_retry=${attempt}`;
}

/**
 * 封面/头像用：未 onLoad 前 opacity:0，失败也不露破图。
 * 父级背景/字母占位继续可见。
 * 失败后自动重试并换缓存参数重新请求，不再一次失败就永久留黑。
 */
export function SoftImg({
  src,
  className,
  onError,
  onLoad,
  alt = '',
  decoding = 'async',
  referrerPolicy = 'no-referrer',
  ...rest
}: SoftImgProps) {
  const url = String(src || '').trim();
  /** 记录「已就绪的 URL」，src 变化时自动回到未就绪，无需额外重置 */
  const [readyUrl, setReadyUrl] = useState('');
  /** 重试状态绑定到具体 url，src 切换后旧计数自动失效并从 0 开始 */
  const [retry, setRetry] = useState<{ url: string; attempt: number }>({
    url: '',
    attempt: 0,
  });
  const attempt = retry.url === url ? retry.attempt : 0;
  const ready = readyUrl === url || loadedUrls.has(url);
  const imgRef = useRef<HTMLImageElement | null>(null);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const notifiedRef = useRef(false);

  const clearRetryTimer = useCallback(() => {
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
  }, []);

  // url 变化：清掉旧重试定时器与已通知标记
  useEffect(() => {
    notifiedRef.current = false;
    clearRetryTimer();
    return clearRetryTimer;
  }, [url, clearRetryTimer]);

  function scheduleRetry(current: number) {
    clearRetryTimer();
    const delay =
      current < FAST_RETRY_DELAYS.length
        ? FAST_RETRY_DELAYS[current]
        : SLOW_RETRY_DELAY_MS;
    timerRef.current = setTimeout(() => {
      timerRef.current = null;
      setRetry({ url, attempt: current + 1 });
    }, delay);
  }

  function handleError(e?: SyntheticEvent<HTMLImageElement>) {
    if (!url) return;
    loadedUrls.delete(url);
    setReadyUrl('');
    if (attempt >= FAST_RETRY_DELAYS.length && !notifiedRef.current) {
      notifiedRef.current = true;
      onError?.(e);
    }
    scheduleRetry(attempt);
  }

  // 缓存命中时部分浏览器不触发 onLoad：挂载/换 src 后主动认 ready
  const attachImg = useCallback(
    (el: HTMLImageElement | null) => {
      imgRef.current = el;
      if (el && el.complete && el.naturalWidth > 0) {
        rememberLoaded(url);
        setReadyUrl(url);
      }
    },
    [url],
  );

  // 失败事件可能早于 onError 绑定（SSR / 浏览器缓存了失败）：挂载后主动按失败处理并进入重试
  useEffect(() => {
    const el = imgRef.current;
    if (!el || !url || ready) return;
    if (el.complete && el.naturalWidth === 0 && timerRef.current === null) {
      handleError();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [url]);

  if (!url) return null;

  return (
    <img
      {...rest}
      ref={attachImg}
      className={['soft-img', className].filter(Boolean).join(' ')}
      data-ready={ready ? '1' : undefined}
      src={withRetryParam(url, attempt)}
      alt={alt}
      decoding={decoding}
      referrerPolicy={referrerPolicy}
      onLoad={(e) => {
        clearRetryTimer();
        notifiedRef.current = false;
        rememberLoaded(url);
        setReadyUrl(url);
        onLoad?.(e);
      }}
      onError={(e) => handleError(e)}
    />
  );
}

type LazyImgProps = Omit<SoftImgProps, 'src'> & {
  src: string;
  /** 距离视口多远开始加载（纵向 / 横向），默认一屏上下各 240px */
  rootMargin?: string;
};

/**
 * 进入（或临近）视口才真正发起请求的图片。
 *
 * 首页一屏之外的海报、横滑架里未滑到的卡片都不会下载，避免同时压几十个
 * 图片请求把插件与元数据接口一起拖慢；占位沿用父级背景，加载后淡入。
 */
export function LazyImg({ src, rootMargin = '240px 320px', ...rest }: LazyImgProps) {
  const holderRef = useRef<HTMLSpanElement>(null);
  const [shown, setShown] = useState(false);

  useEffect(() => {
    if (shown) return;
    const el = holderRef.current;
    if (!el) return;
    if (typeof IntersectionObserver === 'undefined') {
      // 老环境没有 IntersectionObserver：下一帧直接加载，避免在 effect 里同步 setState
      const id = requestAnimationFrame(() => setShown(true));
      return () => cancelAnimationFrame(id);
    }
    const io = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setShown(true);
          io.disconnect();
        }
      },
      { rootMargin },
    );
    io.observe(el);
    return () => io.disconnect();
  }, [rootMargin, shown]);

  return (
    <span ref={holderRef} className="lazy-img">
      {shown ? <SoftImg src={src} {...rest} /> : null}
    </span>
  );
}
