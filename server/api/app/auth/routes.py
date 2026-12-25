"""Auth HTTP routes — opaque cookie session (指南 §5.4.D)."""

import ipaddress
import os

from typing import Any

from fastapi import APIRouter, Depends, HTTPException, Request, Response

from pydantic import BaseModel, Field

import app.auth.store as auth_store
import app.core.rate_limit as rate_limit
from app.core.envelope import Envelope
from app.rexhub.auth_guard import session_token

router = APIRouter(prefix="/api/auth", tags=["auth"])

# 注册低频、登录高频：按客户端 IP 的滑动窗口限流
REGISTER_LIMIT = 5
REGISTER_WINDOW_S = 600
LOGIN_LIMIT = 10
LOGIN_WINDOW_S = 60


class AuthBody(BaseModel):
    username: str = Field(min_length=1, max_length=64)
    password: str = Field(min_length=1, max_length=128)


class ChangePasswordBody(BaseModel):
    current_password: str = Field(min_length=1, max_length=128)
    new_password: str = Field(min_length=1, max_length=128)


class AdminCreateUserBody(BaseModel):
    username: str = Field(min_length=1, max_length=64)
    password: str = Field(min_length=1, max_length=128)
    is_admin: bool = False


class AdminSetRoleBody(BaseModel):
    is_admin: bool


class AdminResetPasswordBody(BaseModel):
    new_password: str = Field(min_length=1, max_length=128)


class CreateApiTokenBody(BaseModel):
    name: str = Field(min_length=1, max_length=40)
    scope: str = Field(default="read", max_length=16)


def _cookie_secure(request: Request) -> bool:
    """Cookie 的 Secure 属性：显式环境变量优先，否则按本次请求的真实协议判断。"""
    override = os.environ.get("SNS_COOKIE_SECURE", "").strip().lower()
    if override in {"1", "true", "yes"}:
        return True
    if override in {"0", "false", "no"}:
        return False
    proto = request.headers.get("x-forwarded-proto", "").split(",")[0].strip().lower()
    if proto:
        return proto == "https"
    return request.url.scheme == "https"


def _set_session_cookie(request: Request, response: Response, raw: str) -> None:
    response.set_cookie(
        key=auth_store.COOKIE_NAME,
        value=raw,
        httponly=True,
        samesite="lax",
        secure=_cookie_secure(request),
        max_age=auth_store.SESSION_DAYS * 24 * 60 * 60,
        path="/",
    )


def _clear_session_cookie(request: Request, response: Response) -> None:
    response.delete_cookie(
        key=auth_store.COOKIE_NAME,
        path="/",
        httponly=True,
        samesite="lax",
        secure=_cookie_secure(request),
    )


def _normalize_ip(value: str | None) -> ipaddress.IPv4Address | ipaddress.IPv6Address | None:
    if not value:
        return None
    try:
        ip = ipaddress.ip_address(value.strip())
    except ValueError:
        return None
    if isinstance(ip, ipaddress.IPv6Address) and ip.ipv4_mapped:
        return ip.ipv4_mapped
    return ip


def _trusted_proxy_networks() -> list[ipaddress.IPv4Network | ipaddress.IPv6Network]:
    raw = os.environ.get("SNS_TRUSTED_PROXIES", "")
    nets: list[ipaddress.IPv4Network | ipaddress.IPv6Network] = []
    for item in raw.split(","):
        item = item.strip()
        if not item:
            continue
        try:
            nets.append(ipaddress.ip_network(item, strict=False))
        except ValueError:
            continue
    return nets


def _is_trusted_proxy(ip: ipaddress.IPv4Address | ipaddress.IPv6Address | None) -> bool:
    if ip is None:
        return False
    if ip.is_loopback:
        return True
    return any(ip.version == net.version and ip in net for net in _trusted_proxy_networks())


def _client_key(request: Request) -> str:
    """限流键：仅当直连方是回环或 SNS_TRUSTED_PROXIES 配置的代理时才信任 XFF。

    从 XFF 右侧取第一个非可信代理地址；未配置时只信任本机回环（Next 代理），
    避免局域网直连伪造 X-Forwarded-For 绕过限流。
    """
    peer = request.client.host if request.client else ""
    peer_ip = _normalize_ip(peer)
    if _is_trusted_proxy(peer_ip):
        forwarded = request.headers.get("x-forwarded-for", "")
        hops = [h.strip() for h in forwarded.split(",") if h.strip()]
        fallback: str | None = None
        for raw in reversed(hops):
            fallback = raw
            ip = _normalize_ip(raw)
            if ip is not None and not _is_trusted_proxy(ip):
                return str(ip)
        if fallback:
            return fallback
    return peer or "unknown"


def _enforce_rate_limit(
    request: Request,
    scope: str,
    *,
    limit: int,
    window_s: float,
) -> None:
    if not rate_limit.allow(scope, _client_key(request), limit=limit, window_s=window_s):
        raise HTTPException(
            status_code=429,
            detail="操作过于频繁，请稍后再试",
            headers={"Retry-After": str(int(window_s))},
        )


def get_optional_user(request: Request) -> dict[str, Any] | None:
    return auth_store.user_from_token(session_token(request))


def require_user(request: Request) -> dict[str, Any]:
    user = get_optional_user(request)
    if not user:
        raise HTTPException(status_code=401, detail="未登录")
    return user


def require_admin(request: Request) -> dict[str, Any]:
    user = require_user(request)
    if not user.get("is_admin"):
        raise HTTPException(status_code=403, detail="需要管理员权限")
    return user


@router.get("/status", response_model=Envelope)
def auth_status() -> Envelope:
    """公开状态：库里是否已有账号（首次部署走创建管理员流程，之后只能登录）。"""
    return Envelope(
        data={"has_users": auth_store.user_count() > 0},
        message="ok",
    )


@router.post("/register", response_model=Envelope)
def register(body: AuthBody, request: Request, response: Response) -> Envelope:
    """首次创建管理员账号；库里已有账号时关闭注册，只能登录。"""
    _enforce_rate_limit(
        request,
        "auth:register",
        limit=REGISTER_LIMIT,
        window_s=REGISTER_WINDOW_S,
    )
    if auth_store.user_count() > 0:
        raise HTTPException(status_code=403, detail="系统已初始化，请使用账号登录")
    try:
        user = auth_store.create_first_admin(body.username, body.password)
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e)) from e
    if user is None:
        raise HTTPException(status_code=403, detail="系统已初始化，请使用账号登录")
    raw = auth_store.create_session(int(user["id"]))
    _set_session_cookie(request, response, raw)
    response.status_code = 201
    return Envelope(
        data={**auth_store.public_user(user), "token": raw},
        message="registered",
        status=201,
    )


@router.post("/login", response_model=Envelope)
def login(body: AuthBody, request: Request, response: Response) -> Envelope:
    _enforce_rate_limit(
        request,
        "auth:login",
        limit=LOGIN_LIMIT,
        window_s=LOGIN_WINDOW_S,
    )
    user = auth_store.get_user_by_username(body.username)
    if not user or not auth_store.verify_password(body.password, user["password_hash"]):
        raise HTTPException(status_code=401, detail="用户名或密码错误")
    raw = auth_store.create_session(int(user["id"]))
    _set_session_cookie(request, response, raw)
    # token 同时返回给 iOS（Bearer）；Web 只依赖 Cookie，忽略该字段
    return Envelope(data={**auth_store.public_user(user), "token": raw}, message="ok")


@router.post("/logout", response_model=Envelope)
def logout(request: Request, response: Response) -> Envelope:
    auth_store.revoke_session(session_token(request))
    _clear_session_cookie(request, response)
    return Envelope(data=None, message="logged_out")


@router.get("/me", response_model=Envelope)
def me(user: dict[str, Any] = Depends(require_user)) -> Envelope:
    return Envelope(data=auth_store.public_user(user), message="ok")


@router.post("/password", response_model=Envelope)
def change_password(
    body: ChangePasswordBody,
    request: Request,
    user: dict[str, Any] = Depends(require_user),
) -> Envelope:
    try:
        auth_store.change_password(
            int(user["id"]),
            body.current_password,
            body.new_password,
            keep_token=session_token(request),
        )
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e)) from e
    return Envelope(data=None, message="password_changed")


@router.get("/users", response_model=Envelope)
def list_users(_admin: dict[str, Any] = Depends(require_admin)) -> Envelope:
    return Envelope(data=auth_store.list_users(), message="ok")


@router.post("/users", response_model=Envelope)
def admin_create_user(
    body: AdminCreateUserBody,
    response: Response,
    _admin: dict[str, Any] = Depends(require_admin),
) -> Envelope:
    """管理员创建用户：角色直接指定。"""
    try:
        user = auth_store.create_user(
            body.username,
            body.password,
            is_admin=body.is_admin,
        )
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e)) from e
    response.status_code = 201
    return Envelope(
        data=auth_store.public_user(user),
        message="created",
        status=201,
    )


@router.put("/users/{user_id}/role", response_model=Envelope)
def admin_set_user_role(
    user_id: int,
    body: AdminSetRoleBody,
    admin: dict[str, Any] = Depends(require_admin),
) -> Envelope:
    """设置 / 取消管理员（不能取消自己，也不能取消最后一个管理员）。"""
    try:
        user = auth_store.set_user_role(
            user_id,
            body.is_admin,
            actor_id=int(admin["id"]),
        )
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e)) from e
    return Envelope(data=auth_store.public_user(user), message="role_updated")


@router.post("/users/{user_id}/sessions/revoke", response_model=Envelope)
def admin_revoke_sessions(
    user_id: int,
    admin: dict[str, Any] = Depends(require_admin),
) -> Envelope:
    """强制某用户下线（吊销其全部会话）。"""
    try:
        revoked = auth_store.revoke_user_sessions(
            user_id,
            actor_id=int(admin["id"]),
        )
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e)) from e
    return Envelope(data={"revoked": revoked}, message="sessions_revoked")


@router.delete("/users/{user_id}", response_model=Envelope)
def admin_delete_user(
    user_id: int,
    admin: dict[str, Any] = Depends(require_admin),
) -> Envelope:
    try:
        auth_store.delete_user(user_id, actor_id=int(admin["id"]))
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e)) from e
    return Envelope(data=None, message="deleted")


@router.post("/users/{user_id}/password", response_model=Envelope)
def admin_reset_password(
    user_id: int,
    body: AdminResetPasswordBody,
    admin: dict[str, Any] = Depends(require_admin),
) -> Envelope:
    if user_id == int(admin["id"]):
        raise HTTPException(
            status_code=400,
            detail="修改自己的密码请使用「修改密码」",
        )
    try:
        auth_store.admin_set_password(user_id, body.new_password)
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e)) from e
    return Envelope(data=None, message="password_reset")


@router.get("/api-tokens", response_model=Envelope)
def list_api_tokens(user: dict[str, Any] = Depends(require_user)) -> Envelope:
    return Envelope(
        data=auth_store.list_api_tokens(int(user["id"])),
        message="ok",
    )


@router.post("/api-tokens", response_model=Envelope)
def create_api_token(
    body: CreateApiTokenBody,
    response: Response,
    user: dict[str, Any] = Depends(require_user),
) -> Envelope:
    """生成 API Key：明文只在创建响应里返回一次。"""
    try:
        created = auth_store.create_api_token(int(user["id"]), body.name, body.scope)
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e)) from e
    response.status_code = 201
    return Envelope(data=created, message="created", status=201)


@router.delete("/api-tokens/{token_id}", response_model=Envelope)
def delete_api_token(
    token_id: int,
    user: dict[str, Any] = Depends(require_user),
) -> Envelope:
    try:
        auth_store.revoke_api_token(int(user["id"]), token_id)
    except ValueError as e:
        raise HTTPException(status_code=404, detail=str(e)) from e
    return Envelope(data=None, message="deleted")
