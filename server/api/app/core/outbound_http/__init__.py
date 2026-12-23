"""出站 HTTP：面板代理 + FlareSolverr（网络设置 / 过盾能力）。

包结构（自底向上依赖，禁止反向 import，避免循环）：
    shared    跨职责底层工具与进程内状态（统一 logger、_host_key、
              cookie 合并、软门 cookie 缓存）
    proxy     面板代理 / FlareSolverr 地址解析（2s TTL 缓存 + 变更钩子）
              与 httpx 客户端工厂
    classify  风控拦截页 / R18 软门 HTML 判定与 access 模式归一
    clearance cf-clearance 凭证存取（内存表 + 磁盘持久化 + preferFlare 粘性）
    flare     FlareSolverr API、共享 session 单飞与过盾请求
    monitor   FlareSolverr session 监控回收定时器（start/stop_flare_monitor）

可变模块级状态（session 表、监控器标志等）只在其定义模块内
经 `global` 变更；跨模块读取一律 `from . import x` 后 `x.attr` 访问。
"""

from .shared import log, merge_cookie_headers  # noqa: F401
from .proxy import (  # noqa: F401
    httpx_client,
    invalidate_outbound_config_cache,
    normalize_flaresolverr_url,
    normalize_proxy_url,
    resolve_flaresolverr_url,
    resolve_proxy_url,
)
from .classify import (  # noqa: F401
    extract_safeid,
    is_r18_safe_shell,
    looks_blocked_html,
    normalize_access,
)
from .clearance import (  # noqa: F401
    get_cached_clearance,
    mark_prefer_flare,
    remember_clearance,
)
from .flare import (  # noqa: F401
    FlareFetchResult,
    flaresolverr_ping,
    flaresolverr_request_full,
    get_flare_traffic_stats,
    get_shared_session_id,
    list_flare_sessions,
    recycle_flare_sessions,
    release_flare_session,
)
from .monitor import start_flare_monitor, stop_flare_monitor  # noqa: F401
