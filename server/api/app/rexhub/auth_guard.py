"""App / 插件接口的统一鉴权。

**只有一套会话**：``/api/auth/login`` 下发的会话 token，存在 ``data/meta.db`` 的
``sessions`` 表里。Web 用 Cookie（``sns_session``）携带，iOS 用
``Authorization: Bearer <token>`` 携带，两者指向同一条会话记录。
设置页生成的 API Key（``api_tokens`` 表）同样以 Bearer 携带，供其他服务直接调用。
"""


from fastapi import HTTPException, Request, status

import app.auth.store as auth_store


def session_token(request: Request) -> str:
    """取会话 token：Cookie（Web）> Authorization: Bearer（iOS）。

    不再接受 URL 查询参数里的原始会话 token，避免 token 进入日志 / 历史记录；
    播放流等无法带 Header 的场景改用短剧路由签发的短期签名 token。
    """
    token = request.cookies.get(auth_store.COOKIE_NAME, "")
    if token:
        return token
    auth = request.headers.get("authorization", "")
    scheme, _, value = auth.partition(" ")
    if scheme.lower() == "bearer":
        return value.strip()
    return ""


def require_session(request: Request) -> dict:
    """校验会话（或 API Key），返回用户；无效则抛 401。"""
    user = auth_store.user_from_token(session_token(request))
    if not user:
        raise HTTPException(
            status_code=status.HTTP_401_UNAUTHORIZED,
            detail="登录已过期，请重新登录",
        )
    return user


def require_admin(request: Request) -> dict:
    """在校验会话的基础上要求管理员身份；普通用户抛 403。"""
    user = require_session(request)
    if not user.get("is_admin"):
        raise HTTPException(
            status_code=status.HTTP_403_FORBIDDEN,
            detail="需要管理员权限",
        )
    return user
