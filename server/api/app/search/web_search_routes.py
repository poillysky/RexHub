"""网络搜索配置（供 MCP web_search 工具使用）。"""

from __future__ import annotations

from typing import Any

from fastapi import APIRouter, Depends, HTTPException
from pydantic import BaseModel, Field

from app.auth.routes import require_admin
import app.core.settings_store as settings_store
from app.core.envelope import Envelope
from app.mcp_api.search_tools import (
    DEFAULT_WEB_SEARCH_PROVIDER,
    LEGACY_WEB_SEARCH_KEY,
    WEB_SEARCH_KEY,
    WEB_SEARCH_PROVIDERS,
    web_search_public,
)

router = APIRouter(prefix="/settings", tags=["settings"])


class WebSearchBody(BaseModel):
    enabled: bool | None = None
    provider: str | None = None
    api_key: str | None = Field(default=None, alias="apiKey")
    base_url: str | None = Field(default=None, alias="baseUrl")

    model_config = {"populate_by_name": True}


def _stored_raw() -> dict[str, Any]:
    raw = settings_store.get_setting(WEB_SEARCH_KEY)
    if not isinstance(raw, dict) or not raw:
        raw = settings_store.get_setting(LEGACY_WEB_SEARCH_KEY)
    return raw if isinstance(raw, dict) else {}


@router.get("/web-search", response_model=Envelope)
def get_web_search(_user: dict[str, Any] | None = Depends(require_admin)) -> Envelope:
    data = web_search_public(_stored_raw())
    return Envelope(data=data, message="ok")


@router.put("/web-search", response_model=Envelope)
def put_web_search(
    body: WebSearchBody,
    _user: dict[str, Any] = Depends(require_admin),
) -> Envelope:
    prev = _stored_raw()
    prev_key = str(prev.get("apiKey") or prev.get("api_key") or "").strip()
    next_key = str(body.api_key or "").strip()
    prev_base = str(prev.get("baseUrl") or prev.get("base_url") or "").strip().rstrip("/")
    prev_provider = str(prev.get("provider") or DEFAULT_WEB_SEARCH_PROVIDER).strip().lower()
    if prev_provider not in WEB_SEARCH_PROVIDERS:
        prev_provider = DEFAULT_WEB_SEARCH_PROVIDER
    provider = str(body.provider or prev_provider).strip().lower()
    if provider not in WEB_SEARCH_PROVIDERS:
        provider = DEFAULT_WEB_SEARCH_PROVIDER
    provider_changed = provider != prev_provider
    if next_key:
        key_out = next_key
    elif provider_changed:
        if provider == "searxng":
            key_out = ""
        else:
            raise HTTPException(status_code=400, detail="请填写当前服务商的 API Key")
    else:
        key_out = prev_key
    if body.base_url is not None:
        base_out = str(body.base_url or "").strip().rstrip("/")
    elif provider_changed:
        base_out = ""
    else:
        base_out = prev_base
    next_cfg = {
        "enabled": bool(prev.get("enabled", False)) if body.enabled is None else bool(body.enabled),
        "provider": provider,
        "apiKey": key_out,
        "baseUrl": base_out,
    }
    saved = settings_store.put_setting(WEB_SEARCH_KEY, next_cfg)
    data = web_search_public(saved["value"])
    data["updated_at"] = saved["updated_at"]
    return Envelope(data=data, message="saved")
