"""P2P Search 服务配置与测试端点。"""

from __future__ import annotations

from typing import Any

from fastapi import APIRouter, Depends, HTTPException, Query
from pydantic import BaseModel, Field

import app.core.settings_store as settings_store
import app.search.p2psearch_client as p2psearch_client
from app.auth.routes import require_admin, require_user
from app.core.service_config import normalize_base

router = APIRouter(tags=["p2psearch"])


def _wrap(data: Any, message: str = "ok", status: int = 200) -> dict[str, Any]:
    return {"data": data, "message": message, "status": status}


class P2PSearchConfigBody(BaseModel):
    enabled: bool = True
    baseUrl: str = Field(default="", max_length=300)
    apiKey: str = Field(default="", max_length=200)
    timeoutSec: float = Field(default=30, ge=5, le=120)
    note: str = Field(default="", max_length=200)


class P2PSearchTestBody(BaseModel):
    baseUrl: str = Field(default="", max_length=300)
    apiKey: str = Field(default="", max_length=200)
    timeoutSec: float | None = Field(default=None, ge=5, le=120)


@router.get("/settings/p2psearch")
def get_p2psearch_settings(
    _user: dict = Depends(require_user),
) -> dict[str, Any]:
    return _wrap(p2psearch_client.get_config(include_secrets=False))


@router.put("/settings/p2psearch")
def put_p2psearch_settings(
    body: P2PSearchConfigBody,
    _admin: dict = Depends(require_admin),
) -> dict[str, Any]:
    base = normalize_base(body.baseUrl)
    if not base:
        raise HTTPException(status_code=400, detail="baseUrl 不能为空")

    def _merged(prev: dict[str, Any]) -> dict[str, Any]:
        api_key = (
            body.apiKey.strip()
            if body.apiKey.strip()
            else str(prev.get("apiKey") or "")
        )
        return {
            "enabled": body.enabled,
            "baseUrl": base,
            "apiKey": api_key,
            "timeoutSec": body.timeoutSec,
            "note": body.note.strip(),
        }

    settings_store.update_setting(p2psearch_client.P2PSEARCH_KEY, _merged)
    p2psearch_client.clear_cache()
    return _wrap(p2psearch_client.get_config(include_secrets=False), "saved")


@router.post("/p2psearch/test")
def p2psearch_test(
    body: P2PSearchTestBody,
    _admin: dict = Depends(require_admin),
) -> dict[str, Any]:
    try:
        p2psearch_client.test_connection(
            base_url=body.baseUrl,
            api_key=body.apiKey,
            timeout_sec=body.timeoutSec,
        )
    except p2psearch_client.P2PSearchError as e:
        return _wrap({"ok": False, "message": str(e)})
    return _wrap({"ok": True, "message": "连接成功"})


@router.get("/p2psearch/search")
def p2psearch_search(
    keyword: str = Query(..., min_length=1, max_length=200),
    limit: int = Query(20, ge=1, le=200),
    wait: int = Query(p2psearch_client.DEFAULT_SEARCH_WAIT_S, ge=1, le=30),
    _user: dict = Depends(require_user),
) -> dict[str, Any]:
    try:
        rows = p2psearch_client.search(keyword, limit=limit, wait=wait)
        return _wrap({"results": rows}, "success")
    except p2psearch_client.P2PSearchError as e:
        raise HTTPException(status_code=502, detail=str(e)) from e
    except Exception as e:
        raise HTTPException(status_code=500, detail=f"P2P Search 搜索失败: {e}") from e
