"""MCP 工具指南接口：设置页「MCP 服务 / 工具 Skill 指南」读取实时工具清单。"""

from __future__ import annotations

from typing import Any

from fastapi import APIRouter, Depends

from app.auth.routes import require_user
from app.core.envelope import Envelope
from app.mcp_api.server import mcp
from app.mcp_api.tool_guide import TOOL_SKILLS

router = APIRouter(prefix="/api/mcp", tags=["mcp"])


def _params(schema: dict[str, Any]) -> list[dict[str, Any]]:
    props = schema.get("properties") or {}
    required = set(schema.get("required") or [])
    out: list[dict[str, Any]] = []
    for name, spec in props.items():
        out.append(
            {
                "name": name,
                "type": str(spec.get("type") or "string"),
                "required": name in required,
                "default": spec.get("default"),
                "enum": [str(v) for v in (spec.get("enum") or [])],
            }
        )
    return out


@router.get("/guide", response_model=Envelope)
async def mcp_guide(_user: dict[str, Any] = Depends(require_user)) -> Envelope:
    tools = await mcp.list_tools()
    items: list[dict[str, Any]] = []
    for tool in tools:
        meta = TOOL_SKILLS.get(tool.name, {})
        items.append(
            {
                "name": tool.name,
                "category": meta.get("category", "其他"),
                "description": tool.description or "",
                "params": _params(tool.input_schema or {}),
                "skill": meta.get("skill", ""),
                "example": meta.get("example", ""),
            }
        )
    return Envelope(data={"tools": items}, message="ok")
