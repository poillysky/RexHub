"""outbound_http 子模块：跨职责共享的底层工具。

- 统一日志通道（保持原模块名 `app.core.outbound_http`，日志行为不变）
- `_host_key` / `merge_cookie_headers` 等纯工具

被上层子模块依赖，自身不依赖任何兄弟模块。
"""

import logging
from urllib.parse import urlparse

# 保持与拆包前一致的 logger 名，日志输出通道零变化
log = logging.getLogger("app.core.outbound_http")


def _host_key(url: str) -> str:
    try:
        return (urlparse(url).hostname or "").lower()
    except Exception:
        return ""


def merge_cookie_headers(*parts: str | None) -> str:
    mapping: dict[str, str] = {}
    for raw in parts:
        for part in str(raw or "").split(";"):
            idx = part.find("=")
            if idx <= 0:
                continue
            name = part[:idx].strip()
            value = part[idx + 1 :].strip()
            if name:
                mapping[name] = value
    return "; ".join(f"{k}={v}" for k, v in mapping.items())
