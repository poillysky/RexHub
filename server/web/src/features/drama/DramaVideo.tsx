'use client';

import { useEffect, useRef, useState } from 'react';
import Hls from 'hls.js';

const VIDEO_FILE_RE = /\.(mp4|m4v|webm|mkv|mov)(?:\?|$)/i;
const MAX_NETWORK_RETRY = 3;
const MAX_MEDIA_RETRY = 2;

export function DramaVideo({
  src,
  poster,
}: {
  src: string;
  poster?: string;
}) {
  const ref = useRef<HTMLVideoElement | null>(null);
  const usingHlsRef = useRef(false);
  const [retryTick, setRetryTick] = useState(0);
  const [failure, setFailure] = useState<{ src: string; message: string } | null>(null);
  const error = failure && failure.src === src ? failure.message : '';

  useEffect(() => {
    const video = ref.current;
    if (!video) return;
    let hls: Hls | null = null;
    let disposed = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let networkRetries = 0;
    let mediaRetries = 0;
    usingHlsRef.current = false;
    setFailure(null);
    const controller = new AbortController();

    const fail = (message: string) => {
      if (!disposed) setFailure({ src, message });
    };

    const destroyHls = () => {
      usingHlsRef.current = false;
      if (timer) {
        clearTimeout(timer);
        timer = null;
      }
      if (hls) {
        hls.destroy();
        hls = null;
      }
    };

    const attachHls = () => {
      if (!Hls.isSupported()) {
        video.src = src;
        return;
      }
      const instance = new Hls({ enableWorker: true });
      hls = instance;
      usingHlsRef.current = true;
      instance.on(Hls.Events.ERROR, (_event, data) => {
        if (!data.fatal || disposed || hls !== instance) return;
        if (data.type === Hls.ErrorTypes.NETWORK_ERROR && networkRetries < MAX_NETWORK_RETRY) {
          const delay = 800 * (networkRetries + 1);
          networkRetries += 1;
          if (timer) clearTimeout(timer);
          timer = setTimeout(() => {
            timer = null;
            if (!disposed && hls === instance) instance.startLoad();
          }, delay);
          return;
        }
        if (data.type === Hls.ErrorTypes.MEDIA_ERROR && mediaRetries < MAX_MEDIA_RETRY) {
          mediaRetries += 1;
          instance.recoverMediaError();
          return;
        }
        destroyHls();
        fail('播放源暂时不可用');
      });
      instance.loadSource(src);
      instance.attachMedia(video);
    };

    const setup = async () => {
      const nativeHls = video.canPlayType('application/vnd.apple.mpegurl');
      if (nativeHls || VIDEO_FILE_RE.test(src)) {
        video.src = src;
        return;
      }
      if (!Hls.isSupported()) {
        video.src = src;
        return;
      }
      let useHls = true;
      try {
        const response = await fetch(src, {
          credentials: 'include',
          signal: controller.signal,
        });
        if (!response.ok) {
          useHls = !/video\//i.test(response.headers.get('content-type') || '');
        } else if (/mpegurl/i.test(response.headers.get('content-type') || '')) {
          useHls = true;
        } else if (response.body) {
          const reader = response.body.getReader();
          try {
            const { value } = await reader.read();
            const head = value
              ? new TextDecoder().decode(value.subarray(0, Math.min(value.length, 128)))
              : '';
            useHls = head.trimStart().startsWith('#EXTM3U');
          } finally {
            await reader.cancel().catch(() => {});
          }
        }
      } catch {
        if (controller.signal.aborted) return;
        // 探测网络异常不转原生标签，直接交 hls.js 自行请求与重试
        useHls = true;
      }
      if (disposed) return;
      if (useHls) attachHls();
      else video.src = src;
    };

    void setup();
    return () => {
      disposed = true;
      controller.abort();
      destroyHls();
      video.removeAttribute('src');
      video.load();
    };
  }, [src, retryTick]);

  return (
    <>
      <video
        ref={ref}
        className="drama-player__video"
        poster={poster || undefined}
        controls
        autoPlay
        playsInline
        preload="metadata"
        onError={(event) => {
          if (!event.currentTarget.currentSrc || usingHlsRef.current) return;
          setFailure({ src, message: '视频播放失败，请切换剧集重试' });
        }}
      />
      {error ? (
        <p className="drama-player__error">
          <span>{error}</span>
          <button
            type="button"
            className="drama-player__retry"
            onClick={() => setRetryTick((n) => n + 1)}
          >
            重试
          </button>
        </p>
      ) : null}
    </>
  );
}
