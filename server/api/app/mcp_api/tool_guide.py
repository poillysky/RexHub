"""每个 MCP 工具的操作 Skill 指南（设置页「工具 Skill 指南」展示用）。

只放人工整理的「怎么用」说明与示例；工具名、描述、参数从 MCP 注册表实时读取，
避免这里与 ``server.py`` 漂移。
"""

from __future__ import annotations

TOOL_SKILLS: dict[str, dict[str, str]] = {
    "search_scope": {
        "category": "聚合检索",
        "skill": (
            "1. 找影视资源优先用本工具，scope='movie'（Bitmagnet+CloudSaver）。\n"
            "2. 找番号 / 片商 / 女优资源用 scope='maker'（AVDB+Bitmagnet+色花堂）。\n"
            "3. 关键词尽量用片名、番号或人名原文；先 page=1、page_size=10，不够再翻页。\n"
            "4. 需要按时间 / 大小 / 来源筛选时传 filter_time / filter_size / source。\n"
            "5. 结果 items 里可直接取 magnet / ed2k / links；要看更多细节再用对应 detail 工具。\n"
            "6. sourceErrors 非空表示个别来源失败，其余来源结果仍可用。"
        ),
        "example": 'search_scope(keyword="流浪地球", scope="movie", page=1, page_size=10)',
    },
    "sehuatang_search": {
        "category": "聚合检索",
        "skill": (
            "1. 已知关键词、想直接查色花堂资源库时使用，关键词至少 2 个字符。\n"
            "2. 可用 sort_type / filter_time / filter_size / region 缩小范围。\n"
            "3. 拿到资源的 hash 后，用 sehuatang_detail 查看链接与预览图。"
        ),
        "example": 'sehuatang_search(keyword="关键词", region="japan_censored")',
    },
    "sehuatang_browse": {
        "category": "聚合检索",
        "skill": (
            "1. 不想指定关键词、想浏览最新或某个板块时使用。\n"
            "2. link_kind 可筛选 magnet / ed2k。\n"
            "3. board / board_fid / board_parent 用于板块过滤，page_size 最大 20。"
        ),
        "example": "sehuatang_browse(page=1, page_size=10, link_kind=\"magnet\")",
    },
    "sehuatang_detail": {
        "category": "聚合检索",
        "skill": (
            "1. 用 sehuatang_search / sehuatang_browse 返回的 hash 查询详情。\n"
            "2. 返回标题、大小、链接、预览图等；hash 为空会报错。"
        ),
        "example": 'sehuatang_detail(hash="<资源 hash>")',
    },
    "bitmagnet_search": {
        "category": "聚合检索",
        "skill": (
            "1. 查电影 / 剧集种子、蓝光、infohash 时使用。\n"
            "2. keyword 必填；可按 sort_type / filter_time / filter_size 筛选。\n"
            "3. 结果里的 infohash 可用于 bitmagnet_detail 查文件列表。"
        ),
        "example": 'bitmagnet_search(keyword="片名", sort_type="relevance")',
    },
    "bitmagnet_detail": {
        "category": "聚合检索",
        "skill": (
            "1. 用 bitmagnet_search 返回的 infohash 查询种子详情。\n"
            "2. 返回文件列表、大小与磁力链接。"
        ),
        "example": 'bitmagnet_detail(hash="<infohash>")',
    },
    "cloudsaver_search": {
        "category": "聚合检索",
        "skill": (
            "1. 查网盘分享 / 磁力条目时使用，keyword 必填。\n"
            "2. 返回的分享链接与提取码直接转述，不要编造。"
        ),
        "example": 'cloudsaver_search(keyword="片名")',
    },
    "media_search": {
        "category": "影视元数据",
        "skill": (
            "1. 查影视元数据时先用本工具，source 可选 tmdb / douban / bangumi / anilist。\n"
            "2. limit 范围 1-12，默认 6。\n"
            "3. 返回 facts 里可能有头条主演姓名与影人 ID，可继续用 media_person_works 多跳查询。"
        ),
        "example": 'media_search(query="流浪地球", source="tmdb", limit=6)',
    },
    "media_detail": {
        "category": "影视元数据",
        "skill": (
            "1. 用 media_search 返回的 media_id（形如 tmdb:movie/123）查详情。\n"
            "2. 返回简介、评分、类型、片长、主演 / 影人 ID、IMDb ID。"
        ),
        "example": 'media_detail(media_id="tmdb:movie/123")',
    },
    "media_person_works": {
        "category": "影视元数据",
        "skill": (
            "1. 用 media_search 的 facts.personIds 或 media_detail 的 cast[].personId。\n"
            "2. name 只用于结果展示，可留空；limit 范围 1-12。"
        ),
        "example": 'media_person_works(person_id="<影人 ID>", name="演员名", limit=8)',
    },
    "av_search": {
        "category": "AV 片库",
        "skill": (
            "1. 按番号查最常用，type='code'（默认）。\n"
            "2. 普通片名用 type='movie'；片商 / 系列 / 导演 / 片单用对应 type。\n"
            "3. 查演员先 type='actor' 拿 id，再用 av_actor_works 列出作品。\n"
            "4. 电影结果含 movieId / code / title，可用于 av_movie。"
        ),
        "example": 'av_search(query="SSIS-001", type="code", limit=8)',
    },
    "av_movie": {
        "category": "AV 片库",
        "skill": (
            "1. 用 av_search 返回的 movieId 查询影片详情。\n"
            "2. 返回片商、演员、标签与磁力种子列表，limit 控制种子条数。"
        ),
        "example": 'av_movie(movie_id="<movieId>", limit=8)',
    },
    "av_actor_works": {
        "category": "AV 片库",
        "skill": (
            "1. 用 av_search(type='actor') 返回的 id 作为 actor_id。\n"
            "2. name 只用于结果展示；limit 范围 1-12。\n"
            "3. 需要翻页时传 page（从 1 开始）；hasMore 为 true 表示还有下一页。"
        ),
        "example": 'av_actor_works(actor_id="<演员 id>", name="演员名", limit=10, page=1)',
    },
    "av_browse": {
        "category": "AV 片库",
        "skill": (
            "1. 按演员 / 片商 / 标签 / 年份 / 月份 / 时长 / 导演 / 系列 / 片单结构化浏览，支持翻页。\n"
            "2. 先拿 ID：演员用 av_search(type='actor')，片商用 av_search(type='maker')，标签用 av_tags，导演/系列/片单用 av_search 对应 type。\n"
            "3. 类型（题材）筛选：av_tags 返回分类 id 与标签 id → av_browse(group=分类id, tag_id=标签id)。\n"
            "   main/year/month/duration 组只支持单选（如 group='main', tag_id='p' 只看可播放）；普通标签组（subject/role/...）可用 tag_ids 逗号分隔多选。\n"
            "4. 片商完整片库：av_browse(maker_id=...)，或直接用 av_maker_works(name=...)。\n"
            "5. category: 0 有码 / 1 无码 / 2 欧美 / 3 FC2 / 4 动漫；sort_by='release' + order_by='desc' 按发行日期倒序。"
        ),
        "example": 'av_browse(category="0", group="subject", tag_id="23", page=1, limit=10)',
    },
    "av_tags": {
        "category": "AV 片库",
        "skill": (
            "1. 先选 category（0 有码 / 1 无码 / 2 欧美 / 3 FC2 / 4 动漫）。\n"
            "2. 返回 categories[]（id 为分组 id，name 如 基本/年份/月份/时长/主题/角色/服装/体型/行为/玩法/类别）与 tags[]（id/name）。\n"
            "3. 把分类 id 传给 av_browse 的 group，标签 id 传给 tag_id：如 group='main', tag_id='p' 只看可播放；普通标签组可传 tag_ids 多选（如 group='subject', tag_ids='23,51'）。"
        ),
        "example": 'av_tags(category="0")',
    },
    "av_maker_works": {
        "category": "AV 片库",
        "skill": (
            "1. 按片商名查完整片库（内部解析 maker id 走完整片库，解析不到退回片商名搜索）。\n"
            "2. 片商名可用 av_search(type='maker') 确认。\n"
            "3. 支持 page 翻页（从 1 开始），limit 范围 1-20。"
        ),
        "example": 'av_maker_works(name="片商名", page=1, limit=10)',
    },
    "av_rank": {
        "category": "AV 片库",
        "skill": (
            "1. 查排行榜：category 0 有码 / 1 无码 / 2 欧美 / 3 FC2（4 动漫无独立榜单）。\n"
            "2. period 可选 daily / weekly / monthly。"
        ),
        "example": 'av_rank(category="0", period="weekly")',
    },
    "av_latest": {
        "category": "AV 片库",
        "skill": (
            "1. 查最新上架影片，支持 category 0-4 与翻页。\n"
            "2. sort_by: update 更新 / release 发行；filter_by: all / magnets 含磁链 / subtitle 含字幕。\n"
            "3. 需要完整片单详情时用 av_movie(movie_id=...)。"
        ),
        "example": 'av_latest(category="0", page=1, limit=10, filter_by="subtitle")',
    },
    "av_entity": {
        "category": "AV 片库",
        "skill": (
            "1. 查实体详情：kind=maker 片商 / director 导演 / series 系列。\n"
            "2. id 来自 av_search 对应 type 或 av_browse 结果；返回名称、作品数等。\n"
            "3. 看该实体作品用 av_browse(maker_id/director_id/series_id=...)。"
        ),
        "example": 'av_entity(kind="maker", id="<片商 id>")',
    },
    "av_list_detail": {
        "category": "AV 片库",
        "skill": (
            "1. 用 av_search(type='list') 返回的 id 查片单信息。\n"
            "2. 片单内影片用 av_browse(list_id=...) 浏览。"
        ),
        "example": 'av_list_detail(id="<片单 id>")',
    },
    "media_discover": {
        "category": "影视元数据",
        "skill": (
            "1. 按类型 / 年份 / 评分发现影视或动漫：source=tmdb / douban / bangumi / anilist。\n"
            "2. tmdb：media_type=movie|tv，genre 传 TMDB 类型 id，sort 如 popularity.desc，vote_average 最低评分；不支持 year。\n"
            "3. douban：tags 传 '类型,地区,年份'，sort 如 U（最多收藏）；bangumi：year 年份，sort 如 rank；anilist：genre 传英文类型，year 年份。\n"
            "4. 结果里的 mediaId（如 tmdb:movie/123）可直接传给 media_detail 查详情。"
        ),
        "example": 'media_discover(source="tmdb", media_type="movie", genre="878")',
    },
    "sehuatang_boards": {
        "category": "聚合检索",
        "skill": (
            "1. 先查色花堂板块清单（分区 → 板块 → 子分类），返回每个板块的 fid。\n"
            "2. 用 sehuatang_browse(board_fid=...) 浏览该板块最新资源；多个子分类可用 board_fid 的 'fid:typeid' 形式。"
        ),
        "example": "sehuatang_boards()",
    },
    "web_search": {
        "category": "网络",
        "skill": (
            "1. 查演员资料、确认片名、看网上热门时使用。\n"
            "2. 需要 RexHub 已启用网络搜索；未启用会返回 ok:false。\n"
            "3. 返回 ok:false 时如实转述，不要编造结果。"
        ),
        "example": 'web_search(query="演员名 资料", limit=5)',
    },
}
