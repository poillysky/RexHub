"""媒体流代理公共实现（P1-1）。

统一处理：URL/重定向 SSRF 校验、Range 透传、响应头白名单、流式转发与资源释放。
调用方只需传入已解析好的直链与必要请求头（例如网盘 Cookie / UA / Referer）。
"""

import ipaddress
import socket
import threading
from urllib.parse import quote, urljoin, urlparse

import httpx
from fastapi import HTTPException, Request, Response
from fastapi.responses import StreamingResponse

REDIRECT_LIMIT = 3
REDIRECT_CODES = (301, 302, 303, 307, 308)
ALLOWED_MEDIA_TYPES = (
    "video/",
    "audio/",
    "application/vnd.apple.mpegurl",
    "application/x-mpegurl",
    "application/dash+xml",
    "application/octet-stream",
    "binary/octet-stream",
)
_STRIPPED_HEADERS = ("Cookie", "cookie", "Referer", "referer")

_shared_client: httpx.Client | None = None
_shared_client_lock = threading.Lock()


def get_shared_client() -> httpx.Client:
    """进程级共享流式 httpx 客户端（复用连接池；请求结束只关闭响应）。"""
    global _shared_client
    with _shared_client_lock:
        if _shared_client is None or _shared_client.is_closed:
            _shared_client = httpx.Client(
                follow_redirects=False,
                timeout=httpx.Timeout(20.0, read=120.0),
                trust_env=False,
            )
        return _shared_client


def close_shared_client() -> None:
    """关闭并重置共享客户端（供测试清理或进程退出使用）。"""
    global _shared_client
    with _shared_client_lock:
        client, _shared_client = _shared_client, None
    if client is not None:
        client.close()


def is_public_host(host: str) -> bool:
    """主机名/IP 必须是公网地址：拦掉内网、回环、链路本地与保留段。"""
    if not host:
        return False
    try:
        return bool(ipaddress.ip_address(host).is_global)
    except ValueError:
        pass
    if host.lower().endswith(".localhost"):
        return False
    try:
        infos = socket.getaddrinfo(host, None, proto=socket.IPPROTO_TCP)
    except OSError:
        return False
    if not infos:
        return False
    for info in infos:
        ip_text = str(info[4][0]).split("%")[0]
        try:
            if not ipaddress.ip_address(ip_text).is_global:
                return False
        except ValueError:
            return False
    return True


def is_safe_media_url(url: str) -> bool:
    parsed = urlparse(url)
    if parsed.scheme not in {"http", "https"} or not parsed.netloc:
        return False
    return is_public_host(parsed.hostname or "")


def open_stream(
    client: httpx.Client,
    url: str,
    headers: dict[str, str],
) -> httpx.Response:
    """手动逐跳跟随重定向，并校验每一跳都是公网 http(s) 地址。"""
    current = url
    for _ in range(REDIRECT_LIMIT + 1):
        if not is_safe_media_url(current):
            raise HTTPException(status_code=400, detail="片源地址不安全")
        resp = client.send(
            client.build_request("GET", current, headers=headers), stream=True
        )
        if resp.status_code in REDIRECT_CODES:
            location = resp.headers.get("location")
            resp.close()
            if not location:
                raise HTTPException(status_code=502, detail="片源重定向地址缺失")
            nxt = urljoin(current, location)
            if not is_safe_media_url(nxt):
                raise HTTPException(status_code=400, detail="片源重定向到不安全地址")
            if urlparse(nxt).hostname != urlparse(current).hostname:
                # 跨域重定向不把网盘 Cookie 带过去
                for key in _STRIPPED_HEADERS:
                    headers.pop(key, None)
            current = nxt
            continue
        return resp
    raise HTTPException(status_code=502, detail="片源重定向次数过多")


def _wrap_child_proxy_url(base_url: str, target: str) -> str | None:
    t = (target or "").strip()
    if not t or t.startswith("data:"):
        return None
    abs_url = urljoin(base_url, t)
    return f"/api/media/stream-proxy?url={quote(abs_url, safe='')}"


def _rewrite_m3u8_playlist(base_url: str, text: str) -> str:
    import re as _re

    out: list[str] = []
    uri_tags = ("#EXT-X-KEY", "#EXT-X-MAP", "#EXT-X-MEDIA", "#EXT-X-I-FRAME-STREAM-INF", "#EXT-X-SESSION-KEY")
    for line in text.split("\n"):
        s = line.strip()
        if s.startswith("#"):
            if s.startswith(uri_tags) and 'URI="' in line:
                line = _re.sub(
                    r'URI="([^"]*)"',
                    lambda m: f'URI="{_wrap_child_proxy_url(base_url, m.group(1)) or m.group(1)}"',
                    line,
                    count=1,
                )
            out.append(line)
        elif not s:
            out.append(line)
        else:
            out.append(_wrap_child_proxy_url(base_url, s) or line)
    return "\n".join(out)


def proxy_media_stream(
    request: Request,
    url: str,
    *,
    headers: dict[str, str] | None = None,
    fallback_content_type: str = "",
) -> StreamingResponse:
    """拉取远端音视频流并透传给客户端。"""
    if not is_safe_media_url(url):
        raise HTTPException(status_code=400, detail="片源地址不安全")

    merged = dict(headers or {})
    merged.setdefault("User-Agent", "RexHub-Media/1.0")
    merged.setdefault("Accept", "*/*")
    range_header = request.headers.get("range")
    looks_hls_url = urlparse(url).path.lower().endswith(".m3u8")
    allow_hls_rewrite = not fallback_content_type
    if range_header and not (allow_hls_rewrite and looks_hls_url):
        merged["Range"] = range_header

    client = get_shared_client()
    try:
        upstream = open_stream(client, url, merged)
    except HTTPException:
        raise
    except httpx.HTTPError as exc:
        raise HTTPException(status_code=502, detail="片源直链拉取失败") from exc

    if upstream.status_code >= 400:
        code = upstream.status_code
        upstream.close()
        if code == 429:
            detail = "片源直链被上游限流（429），请稍后重试或换一条片源"
        elif code in (401, 403):
            detail = f"片源直链需要鉴权或已失效（{code}），可换一条或外部打开"
        else:
            detail = f"片源直链返回 {code}，可能已失效，可换一条或外部打开"
        raise HTTPException(status_code=502, detail=detail)

    content_type = (
        (upstream.headers.get("content-type") or "").split(";")[0].strip().lower()
    )
    if allow_hls_rewrite and ("mpegurl" in content_type or looks_hls_url):
        try:
            if upstream.status_code == 206:
                upstream.close()
                clean_m = {k: v for k, v in merged.items() if k.lower() != "range"}
                upstream = open_stream(client, url, clean_m)
            final_url = str(upstream.url)
            raw_bytes = bytearray()
            for chunk in upstream.iter_bytes(64 * 1024):
                raw_bytes.extend(chunk)
                if len(raw_bytes) > 16 * 1024 * 1024:
                    raise HTTPException(status_code=502, detail="m3u8 清单过大")
        finally:
            upstream.close()
        text = raw_bytes.decode("utf-8", "replace")
        if text.lstrip("\ufeff").lstrip().startswith("#EXTM3U"):
            rewritten = _rewrite_m3u8_playlist(final_url, text)
            return Response(
                content=rewritten.encode("utf-8"),
                status_code=200,
                headers={
                    "Content-Type": "application/vnd.apple.mpegurl; charset=utf-8",
                    "Cache-Control": "private, max-age=0",
                    "X-Content-Type-Options": "nosniff",
                },
            )
        return Response(content=bytes(raw_bytes), status_code=upstream.status_code)

    if content_type and not content_type.startswith(ALLOWED_MEDIA_TYPES):
        upstream.close()
        raise HTTPException(
            status_code=502,
            detail=f"片源返回的不是音视频流（{content_type}），可外部打开",
        )

    def body():
        try:
            for chunk in upstream.iter_bytes(64 * 1024):
                yield chunk
        finally:
            upstream.close()

    passthrough = {
        "Cache-Control": "private, max-age=0",
        "Accept-Ranges": "bytes",
        "X-Content-Type-Options": "nosniff",
    }
    for name in (
        "content-type",
        "content-length",
        "content-range",
        "accept-ranges",
        "etag",
        "last-modified",
    ):
        value = upstream.headers.get(name)
        if value:
            passthrough[name] = value
    # 部分 CDN 不给类型或返回 octet-stream，按调用方约定兜底为 MP4
    if fallback_content_type and passthrough.get("content-type") in (
        None,
        "",
        "application/octet-stream",
        "binary/octet-stream",
    ):
        passthrough["content-type"] = fallback_content_type

    return StreamingResponse(
        body(), status_code=upstream.status_code, headers=passthrough
    )
