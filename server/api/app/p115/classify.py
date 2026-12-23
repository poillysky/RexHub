"""转存资源分类：先识别地区（日本/国产/欧美），再匹配类型（有码/无码/素人/FC2）。

分类表来自 ``maps/makers/av-makers.*.json``（厂牌 → kind / 番号前缀）与
``maps/regions/regions.json``（六区顺序、label、navPath），不额外硬编码。
"""


import json
import re
from functools import lru_cache
from typing import Any
from urllib.parse import parse_qs, unquote, urlparse

from app.core.maps_paths import av_makers, regions_doc
from app.core.region_meta import resolve_fs_region

# av-makers 的 kind → 六区 id
_KIND_TO_REGION: dict[str, str] = {
    "有码": "japan_censored",
    "无码": "japan_uncensored",
    "素人": "japan_amateur",
    "FC2": "fc2",
    "国产": "china",
    "欧美": "western",
}

# 六区 id → 粗地区（日本 / 国产 / 欧美）
_REGION_GROUP: dict[str, str] = {
    "japan_censored": "japan",
    "japan_uncensored": "japan",
    "japan_amateur": "japan",
    "fc2": "japan",
    "china": "china",
    "western": "western",
}

# 粗地区（论坛 regionByKey）→ 六区：仅能唯一确定的直接映射
_COARSE_TO_REGION: dict[str, str] = {
    "china": "china",
    "western": "western",
}

# 粗地区 → 所属粗地区（论坛 japan 覆盖全部日本分区）
_COARSE_TO_GROUP: dict[str, str] = {
    "japan": "japan",
    "china": "china",
    "western": "western",
}

_FC2_RE = re.compile(r"FC2[-_\s]?PPV|(?<![A-Z0-9])FC2(?![A-Z0-9])", re.I)

# 日本内部多类型冲突时，更具体的类型优先于泛化的「有码」
_JAPAN_TYPE_PRIORITY = ("fc2", "japan_amateur", "japan_uncensored", "japan_censored")


def maker_kind_options() -> list[dict[str, str]]:
    """六区清单（分类 / 类型），顺序取 regions.json。"""
    doc = regions_doc()
    regions = doc.get("regions") if isinstance(doc, dict) else {}
    regions = regions if isinstance(regions, dict) else {}
    out: list[dict[str, str]] = []
    for rid in doc.get("order") or []:
        meta = regions.get(rid)
        if not isinstance(meta, dict):
            continue
        nav = [p for p in str(meta.get("navPath") or "").split("/") if p]
        # navPath: 片区/日本/有码 → category=日本, type=有码
        category = nav[1] if len(nav) >= 3 else ""
        kind = nav[2] if len(nav) >= 3 else ""
        label = str(meta.get("label") or rid)
        out.append(
            {
                "id": str(rid),
                "category": category or label,
                "type": kind,
                "label": f"{category} · {kind}" if category and kind else label,
            }
        )
    return out


def _region_of_kind(kind: str) -> str | None:
    k = str(kind or "").strip()
    if k in _KIND_TO_REGION:
        return _KIND_TO_REGION[k]
    return resolve_fs_region(k)


def _hint_region(hint: str | None) -> str | None:
    """显式提示 → 六区 id（如 有码/国产/日本无码 等）。"""
    h = str(hint or "").strip()
    if not h:
        return None
    if h in _KIND_TO_REGION:
        return _KIND_TO_REGION[h]
    rid = resolve_fs_region(h)
    return rid if rid in {o["id"] for o in maker_kind_options()} else None


@lru_cache(maxsize=1)
def _maker_index() -> dict[str, Any]:
    """构建匹配索引：前缀 / 厂牌名 → 六区 id 集合（地区识别 + 类型匹配共用）。"""
    prefix_regions: dict[str, set[str]] = {}
    western_prefixes: set[str] = set()
    maker_names: list[tuple[str, str, bool]] = []
    for region_file in ("japan", "china", "western"):
        try:
            path = av_makers(region_file)
            data = json.loads(path.read_text(encoding="utf-8"))
        except Exception:
            continue
        for item in data if isinstance(data, list) else []:
            if not isinstance(item, dict):
                continue
            region = _KIND_TO_REGION.get(str(item.get("kind") or "").strip())
            if not region:
                continue
            maker = str(item.get("maker") or "").strip()
            is_ascii = maker.isascii()
            # 英文厂牌名太短（如 Red / AV）容易误伤普通文本，要求 ≥4 且整词匹配
            if (is_ascii and len(maker) >= 4) or (not is_ascii and len(maker) >= 2):
                maker_names.append((maker.casefold(), region, is_ascii))
            for raw in item.get("prefixes") or []:
                p = str(raw or "").strip()
                if not p:
                    continue
                key = re.sub(r"[_\s]+", "-", p.upper())
                prefix_regions.setdefault(key, set()).add(region)
                if region_file == "western":
                    western_prefixes.add(key)
    # 别名并入（1PONDO → 1PON、CARIBBEANCOM → CARIB 等）
    try:
        from app.search.av.prefixes import PREFIX_CANONICAL

        for alias, canonical in PREFIX_CANONICAL.items():
            regs = prefix_regions.get(canonical)
            if regs:
                prefix_regions.setdefault(alias, set()).update(regs)
                if canonical in western_prefixes:
                    western_prefixes.add(alias)
    except Exception:
        pass

    # 标准前缀需跟分隔符或数字；欧美厂牌名只要求词边界
    std_keys = sorted(
        (k for k in prefix_regions if k not in western_prefixes),
        key=len,
        reverse=True,
    )
    western_keys = sorted(western_prefixes, key=len, reverse=True)
    std_re = (
        re.compile(
            r"(?<![A-Z0-9])("
            + "|".join(re.escape(k) for k in std_keys)
            + r")(?=[-_\s.]?\d)",
            re.I,
        )
        if std_keys
        else None
    )
    western_re = (
        re.compile(
            r"(?<![A-Z0-9])("
            + "|".join(re.escape(k) for k in western_keys)
            + r")(?![A-Z0-9])",
            re.I,
        )
        if western_keys
        else None
    )
    maker_names.sort(key=lambda x: len(x[0]), reverse=True)
    ascii_pairs = [(n, r) for n, r, is_ascii in maker_names if is_ascii]
    ascii_map = {n: r for n, r in ascii_pairs}
    ascii_re = (
        re.compile(
            r"(?<![a-z0-9])("
            + "|".join(re.escape(n) for n, _ in ascii_pairs)
            + r")(?![a-z0-9])",
            re.I,
        )
        if ascii_pairs
        else None
    )
    cjk_names = [(n, r) for n, r, is_ascii in maker_names if not is_ascii]
    return {
        "prefix_regions": prefix_regions,
        "std_re": std_re,
        "western_re": western_re,
        "ascii_map": ascii_map,
        "ascii_re": ascii_re,
        "cjk_names": cjk_names,
    }


def _board_coarse_region(board_fid: str | None) -> str | None:
    """论坛板块 fid → 粗地区（japan / china / western / mixed / other）。"""
    if not board_fid:
        return None
    try:
        from app.search.forum_region_tags import resolve_forum_region

        tag = str(resolve_forum_region(board_fid) or "").strip().lower()
        return tag or None
    except Exception:
        return None


def _normalize_key(raw: str) -> str:
    return re.sub(r"[_\s]+", "-", (raw or "").strip().upper())


def _filename_from_url(url: str) -> str:
    u = (url or "").strip()
    if not u:
        return ""
    low = u.lower()
    if low.startswith("ed2k://"):
        parts = u.split("|")
        # ed2k://|file|name|size|hash|/
        if len(parts) >= 3:
            return unquote(parts[2])
        return ""
    if low.startswith("magnet:"):
        try:
            qs = parse_qs(urlparse(u).query)
            dn = (qs.get("dn") or [""])[0]
            return unquote(dn)
        except Exception:
            return ""
    return ""


def _matched_prefixes(blob: str, index: dict[str, Any]) -> set[str]:
    """文本中命中的前缀（规范键）。"""
    out: set[str] = set()
    if not blob:
        return out
    for regex_key in ("std_re", "western_re"):
        regex = index[regex_key]
        if regex is None:
            continue
        for m in regex.finditer(blob):
            key = _normalize_key(m.group(1))
            if key:
                out.add(key)
    return out


def _matched_maker_regions(blob: str, index: dict[str, Any]) -> set[str]:
    """文本中命中的厂牌名 → 六区 id 集合。"""
    out: set[str] = set()
    if not blob:
        return out
    folded = blob.casefold()
    ascii_re = index["ascii_re"]
    if ascii_re is not None:
        for m in ascii_re.finditer(folded):
            reg = index["ascii_map"].get(m.group(1))
            if reg:
                out.add(reg)
    for name, region in index["cjk_names"]:
        if name in folded:
            out.add(region)
    return out


def classify_maker_kind(
    text: str = "",
    *,
    urls: list[str] | None = None,
    kind_hint: str | None = None,
    region_hint: str | None = None,
    board_fid: str | None = None,
) -> str | None:
    """返回六区 id（如 japan_censored），无法判断返回 None。

    流程：显式提示 → 地区识别（日本/国产/欧美）→ 地区内类型匹配。
    """
    # 1) 显式提示（片商页面分类 / 地区参数）
    for hint in (kind_hint, region_hint):
        rid = _hint_region(hint)
        if rid:
            return rid

    # 2) 收集文本信号
    parts = [str(text or ""), str(kind_hint or "")]
    for u in urls or []:
        parts.append(_filename_from_url(str(u)))
    blob = " ".join(p for p in parts if p).strip()

    index = _maker_index()
    prefix_regions: dict[str, set[str]] = index["prefix_regions"]
    prefix_candidates: set[str] = set()
    maker_candidates: set[str] = set()
    if blob:
        if _FC2_RE.search(blob):
            prefix_candidates.add("fc2")
        for key in _matched_prefixes(blob, index):
            prefix_candidates.update(prefix_regions.get(key) or ())
        maker_candidates.update(_matched_maker_regions(blob, index))

    # 3) 地区识别：厂牌名 > 板块地区 > 前缀
    coarse = _board_coarse_region(board_fid)
    board_group = _COARSE_TO_GROUP.get(coarse or "")
    prefix_groups = {_REGION_GROUP[r] for r in prefix_candidates if r in _REGION_GROUP}
    maker_groups = {_REGION_GROUP[r] for r in maker_candidates if r in _REGION_GROUP}
    candidate_groups = prefix_groups | maker_groups

    region_group: str | None = None
    if len(maker_groups) == 1:
        region_group = next(iter(maker_groups))
    elif len(candidate_groups) == 1:
        region_group = next(iter(candidate_groups))
    elif len(candidate_groups) > 1:
        # 跨地区冲突（如 MDL 同时属日本有码/国产）：用板块地区消歧；仍冲突则不猜
        if board_group in candidate_groups:
            region_group = board_group
        else:
            return None
    elif board_group:
        # 文本无命中：国产/欧美可由板块直接确定；日本无法确定类型
        if board_group == "japan":
            return None
        return _COARSE_TO_REGION[board_group]

    if region_group is None:
        return None

    # 4) 地区内类型匹配
    in_region = sorted(
        r
        for r in (prefix_candidates | maker_candidates)
        if _REGION_GROUP.get(r) == region_group
    )
    if not in_region:
        if region_group in ("china", "western"):
            return _COARSE_TO_REGION[region_group]
        return None
    if region_group in ("china", "western"):
        return _COARSE_TO_REGION[region_group]
    # 日本：同前缀跨类型（有码 vs 素人）时，具体类型优先
    for rid in _JAPAN_TYPE_PRIORITY:
        if rid in in_region:
            return rid
    return None
