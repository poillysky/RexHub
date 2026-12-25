# RexHub 后端 RBAC 矩阵（由 export_all.py 生成）

- 路由操作总数：**178**（`/api` 177 + `/health` 1）
- 分类统计：admin=69，session=103，public=6，unknown=0
- AST 全局扫描文件数：147，发现装饰器路由函数 170 个（含工厂内重复模板/别名装饰器；唯一 OpenAPI 操作以本表 178 行为准）。

| Method | Path | Auth | 分类来源 | Rust crate | 依据 | 补充说明 | 源码位置 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| GET | `/api/admin/services` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 |  | `server/api/app/rexhub/routers/admin.py:84` |
| POST | `/api/admin/services` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 |  | `server/api/app/rexhub/routers/admin.py:98` |
| POST | `/api/admin/services/probe` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 |  | `server/api/app/rexhub/routers/admin.py:103` |
| DELETE | `/api/admin/services/{service_id}` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 |  | `server/api/app/rexhub/routers/admin.py:110` |
| GET | `/api/auth/api-tokens` | `session` | ast_auto | `rexhub-auth` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/auth/routes.py:354` |
| POST | `/api/auth/api-tokens` | `session` | ast_auto | `rexhub-auth` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/auth/routes.py:362` |
| DELETE | `/api/auth/api-tokens/{token_id}` | `session` | ast_auto | `rexhub-auth` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/auth/routes.py:377` |
| POST | `/api/auth/login` | `public` | manual_review | `rexhub-auth` | 登录接口本身公开：IP 滑动窗口限流 + 用户名密码校验，成功后下发 session Cookie 与 Bearer token。 |  | `server/api/app/auth/routes.py:215` |
| POST | `/api/auth/logout` | `public` | manual_review | `rexhub-auth` | 登出无强制登录依赖：revoke_session(session_token(request)) 对空 token 幂等，随后清 Cookie，匿名调用返回 ok。 |  | `server/api/app/auth/routes.py:232` |
| GET | `/api/auth/me` | `session` | ast_auto | `rexhub-auth` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/auth/routes.py:239` |
| POST | `/api/auth/password` | `session` | ast_auto | `rexhub-auth` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/auth/routes.py:244` |
| POST | `/api/auth/register` | `public` | manual_review | `rexhub-auth` | 注册/首管创建接口公开：仅在库里尚无账号时创建首个管理员（首管之后是否允许由 routes.py 内部 user_count 判断），不做登录校验。 |  | `server/api/app/auth/routes.py:188` |
| GET | `/api/auth/status` | `public` | manual_review | `rexhub-auth` | 公开状态接口：仅返回 has_users，无鉴权依赖，用于首登页判断是否已有账号。 |  | `server/api/app/auth/routes.py:179` |
| GET | `/api/auth/users` | `admin` | ast_auto | `rexhub-auth` | Depends(require_admin)；需管理员权限 |  | `server/api/app/auth/routes.py:262` |
| POST | `/api/auth/users` | `admin` | ast_auto | `rexhub-auth` | Depends(require_admin)；需管理员权限 |  | `server/api/app/auth/routes.py:267` |
| DELETE | `/api/auth/users/{user_id}` | `admin` | ast_auto | `rexhub-auth` | Depends(require_admin)；需管理员权限 |  | `server/api/app/auth/routes.py:324` |
| POST | `/api/auth/users/{user_id}/password` | `admin` | ast_auto | `rexhub-auth` | Depends(require_admin)；需管理员权限 |  | `server/api/app/auth/routes.py:336` |
| PUT | `/api/auth/users/{user_id}/role` | `admin` | ast_auto | `rexhub-auth` | Depends(require_admin)；需管理员权限 |  | `server/api/app/auth/routes.py:290` |
| POST | `/api/auth/users/{user_id}/sessions/revoke` | `admin` | ast_auto | `rexhub-auth` | Depends(require_admin)；需管理员权限 |  | `server/api/app/auth/routes.py:308` |
| GET | `/api/avdb/health` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） |  | `server/api/app/search/avdb_routes.py:36` |
| POST | `/api/avdb/test` | `admin` | ast_auto | `rexhub-search` | Depends(require_admin)；需管理员权限 |  | `server/api/app/search/avdb_routes.py:46` |
| GET | `/api/browse` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/search/resource_routes.py:144` |
| GET | `/api/cloudsaver/health` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） |  | `server/api/app/search/cloudsaver_routes.py:38` |
| GET | `/api/cloudsaver/search` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） |  | `server/api/app/search/cloudsaver_routes.py:61` |
| POST | `/api/cloudsaver/test` | `admin` | ast_auto | `rexhub-search` | Depends(require_admin)；需管理员权限 |  | `server/api/app/search/cloudsaver_routes.py:43` |
| GET | `/api/magnet/detail` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/search/magnet_routes.py:53` |
| GET | `/api/magnet/meta` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/search/magnet_routes.py:179` |
| GET | `/api/magnet/preview` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/search/magnet_routes.py:121` |
| GET | `/api/magnet/resolve` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/search/magnet_routes.py:69` |
| GET | `/api/magnet/search` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/search/magnet_routes.py:26` |
| GET | `/api/makers/account` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:302` |
| GET | `/api/makers/actor-detail` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:264` |
| GET | `/api/makers/actor-recommend` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:272` |
| GET | `/api/makers/actors` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:107` |
| GET | `/api/makers/browse` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:125` |
| GET | `/api/makers/entity` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:255` |
| GET | `/api/makers/hot-reviews` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:89` |
| GET | `/api/makers/image` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:175` |
| GET | `/api/makers/latest` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:50` |
| GET | `/api/makers/list-detail` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:288` |
| GET | `/api/makers/lists/related` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:278` |
| GET | `/api/makers/movie-search` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:198` |
| GET | `/api/makers/movie/{movie_id}` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:239` |
| GET | `/api/makers/movie/{movie_id}/play-sources` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:245` |
| GET | `/api/makers/movies` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:214` |
| GET | `/api/makers/playback` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:37` |
| GET | `/api/makers/rank` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:28` |
| GET | `/api/makers/recent-viewed` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:296` |
| GET | `/api/makers/recommend` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:83` |
| GET | `/api/makers/reviews` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:97` |
| GET | `/api/makers/search` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:189` |
| GET | `/api/makers/tags` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:117` |
| GET | `/api/makers/top` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:62` |
| GET | `/api/makers/torrents` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:228` |
| GET | `/api/makers/years` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。 | `server/api/app/makers/router.py:77` |
| GET | `/api/mcp/guide` | `session` | ast_auto | `rexhub-mcp` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 仅登录可读（Depends(require_user)）；注意它与外层 MCP Bearer 中间件保护的 /api/mcp Streamable HTTP 是不同入口。 | `server/api/app/mcp_api/guide_routes.py:34` |
| GET | `/api/media/cover-proxy` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/media.py:163` |
| GET | `/api/media/moreplay-proxy` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/core/moreplay_routes.py:733` |
| GET | `/api/media/moreplay/streams` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/core/moreplay_routes.py:649` |
| GET | `/api/media/moreplay/streams/live` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/core/moreplay_routes.py:698` |
| GET | `/api/media/stream-proxy` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/media.py:202` |
| GET | `/api/moreplay/sites` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/core/moreplay_routes.py:636` |
| POST | `/api/moreplay/test` | `admin` | ast_auto | `rexhub-media` | 函数体调用 require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/core/moreplay_routes.py:619` |
| GET | `/api/moviepilot/detail` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_session)]) 已要求登录；额外管理员要求见 auth 列。 | `server/api/app/core/moviepilot_routes.py:171` |
| POST | `/api/moviepilot/download` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_session)]) 已要求登录；额外管理员要求见 auth 列。 | `server/api/app/core/moviepilot_routes.py:927` |
| GET | `/api/moviepilot/download/status` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_session)]) 已要求登录；额外管理员要求见 auth 列。 | `server/api/app/core/moviepilot_routes.py:966` |
| GET | `/api/moviepilot/list` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_session)]) 已要求登录；额外管理员要求见 auth 列。 | `server/api/app/core/moviepilot_routes.py:138` |
| GET | `/api/moviepilot/media-search` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_session)]) 已要求登录；额外管理员要求见 auth 列。 | `server/api/app/core/moviepilot_routes.py:592` |
| GET | `/api/moviepilot/person` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_session)]) 已要求登录；额外管理员要求见 auth 列。 | `server/api/app/core/moviepilot_routes.py:463` |
| GET | `/api/moviepilot/person/credits` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_session)]) 已要求登录；额外管理员要求见 auth 列。 | `server/api/app/core/moviepilot_routes.py:504` |
| GET | `/api/moviepilot/related` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_session)]) 已要求登录；额外管理员要求见 auth 列。 | `server/api/app/core/moviepilot_routes.py:204` |
| GET | `/api/moviepilot/search` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_session)]) 已要求登录；额外管理员要求见 auth 列。 | `server/api/app/core/moviepilot_routes.py:676` |
| POST | `/api/moviepilot/test` | `admin` | ast_auto | `rexhub-media` | Depends(require_admin)；需管理员权限 | 路由级 APIRouter(dependencies=[Depends(require_session)]) 已要求登录；额外管理员要求见 auth 列。 | `server/api/app/core/moviepilot_routes.py:77` |
| GET | `/api/p2psearch/search` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/search/p2psearch_routes.py:87` |
| POST | `/api/p2psearch/test` | `admin` | ast_auto | `rexhub-search` | Depends(require_admin)；需管理员权限 |  | `server/api/app/search/p2psearch_routes.py:71` |
| GET | `/api/pan/account` | `session` | ast_auto | `rexhub-pan` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/pan.py:242` |
| GET | `/api/pan/cloud` | `session` | ast_auto | `rexhub-pan` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/pan.py:254` |
| POST | `/api/pan/cloud` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:271` |
| POST | `/api/pan/cloud/clear` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:317` |
| POST | `/api/pan/cloud/delete` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:336` |
| POST | `/api/pan/cloud/retry` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:303` |
| POST | `/api/pan/copy` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:600` |
| POST | `/api/pan/delete` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:539` |
| GET | `/api/pan/extract/config` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:676` |
| PUT | `/api/pan/extract/config` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:683` |
| GET | `/api/pan/extract/preview` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:694` |
| POST | `/api/pan/extract/start` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:710` |
| GET | `/api/pan/extract/status` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:704` |
| POST | `/api/pan/extract/stop` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:720` |
| POST | `/api/pan/folder` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:524` |
| GET | `/api/pan/list` | `session` | ast_auto | `rexhub-pan` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/pan.py:507` |
| POST | `/api/pan/move` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:585` |
| POST | `/api/pan/offline` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:350` |
| GET | `/api/pan/play` | `session` | ast_auto | `rexhub-pan` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/pan.py:659` |
| GET | `/api/pan/progress` | `session` | ast_auto | `rexhub-pan` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） | 仅登录可读（require_session）；按当前用户 id 读取进度，include_legacy 仅对 is_admin 为 True。 | `server/api/app/rexhub/routers/pan.py:726` |
| PUT | `/api/pan/progress` | `session` | ast_auto | `rexhub-pan` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/pan.py:740` |
| POST | `/api/pan/rename` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:554` |
| POST | `/api/pan/rename-batch` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:569` |
| POST | `/api/pan/save` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:286` |
| POST | `/api/pan/share` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:446` |
| GET | `/api/pan/thumb` | `session` | ast_auto | `rexhub-pan` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/pan.py:761` |
| POST | `/api/pan/upload` | `admin` | ast_auto | `rexhub-pan` | 函数体调用 _require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/pan.py:615` |
| GET | `/api/prefix` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 仅登录可读（require_user）；bust/refresh=1 清缓存或增量刷新仅对 is_admin 用户生效，普通用户该参数被静默忽略。 | `server/api/app/search/resource_routes.py:107` |
| GET | `/api/prefix-covers` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 仅登录可读（require_user）；bust/refresh=1 清缓存或增量刷新仅对 is_admin 用户生效，普通用户该参数被静默忽略。 | `server/api/app/search/resource_routes.py:23` |
| GET | `/api/prefix-range` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 仅登录可读（require_user）；bust/refresh=1 清缓存或增量刷新仅对 is_admin 用户生效，普通用户该参数被静默忽略。 | `server/api/app/search/resource_routes.py:53` |
| PUT | `/api/prefix-range` | `admin` | ast_auto | `rexhub-search` | Depends(require_admin)；需管理员权限 |  | `server/api/app/search/resource_routes.py:88` |
| GET | `/api/resources/search` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/search/resource_routes.py:180` |
| GET | `/api/resources/{hash}` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/search/resource_routes.py:248` |
| GET | `/api/search` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/search.py:153` |
| GET | `/api/search/scope` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/search/scope_routes.py:893` |
| GET | `/api/search/services` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/search.py:131` |
| GET | `/api/services` | `session` | ast_auto | `rexhub-system` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/services.py:49` |
| GET | `/api/services/{service_id}/media` | `session` | ast_auto | `rexhub-system` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/services.py:88` |
| GET | `/api/settings/avdb` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） |  | `server/api/app/search/avdb_routes.py:41` |
| PUT | `/api/settings/avdb` | `admin` | ast_auto | `rexhub-search` | Depends(require_admin)；需管理员权限 |  | `server/api/app/search/avdb_routes.py:68` |
| GET | `/api/settings/bitmagnet-db` | `session` | ast_auto | `rexhub-system` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 仅登录可读（require_user）；普通用户 GET 时 dsn 被置为空串 "" 而非明文/部分掩码，admin 才返回完整 DSN；PUT 仅管理员。 | `server/api/app/core/db_settings_routes.py:115` |
| PUT | `/api/settings/bitmagnet-db` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | PUT 需管理员（require_admin）；修改 DSN 后立即 close_pool 重建连接池。 | `server/api/app/core/db_settings_routes.py:129` |
| GET | `/api/settings/bitmagnet-db/backups` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | 数据库备份/恢复/连通测试全部 require_admin；业务失败部分场景仍返回 HTTP 200 + Envelope(ok:false)。 | `server/api/app/core/db_settings_routes.py:153` |
| POST | `/api/settings/bitmagnet-db/backups/export` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | 数据库备份/恢复/连通测试全部 require_admin；业务失败部分场景仍返回 HTTP 200 + Envelope(ok:false)。 | `server/api/app/core/db_settings_routes.py:166` |
| POST | `/api/settings/bitmagnet-db/backups/import` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | 数据库备份/恢复/连通测试全部 require_admin；业务失败部分场景仍返回 HTTP 200 + Envelope(ok:false)。 | `server/api/app/core/db_settings_routes.py:179` |
| GET | `/api/settings/bitmagnet-db/backups/progress` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | 数据库备份/恢复/连通测试全部 require_admin；业务失败部分场景仍返回 HTTP 200 + Envelope(ok:false)。 | `server/api/app/core/db_settings_routes.py:157` |
| POST | `/api/settings/bitmagnet-db/backups/upload-import` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | 数据库备份/恢复/连通测试全部 require_admin；业务失败部分场景仍返回 HTTP 200 + Envelope(ok:false)。 | `server/api/app/core/db_settings_routes.py:196` |
| POST | `/api/settings/bitmagnet-db/test` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | 数据库备份/恢复/连通测试全部 require_admin；业务失败部分场景仍返回 HTTP 200 + Envelope(ok:false)。 | `server/api/app/core/db_settings_routes.py:146` |
| GET | `/api/settings/cloudsaver` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） |  | `server/api/app/search/cloudsaver_routes.py:81` |
| PUT | `/api/settings/cloudsaver` | `admin` | ast_auto | `rexhub-search` | Depends(require_admin)；需管理员权限 |  | `server/api/app/search/cloudsaver_routes.py:88` |
| GET | `/api/settings/icon-libraries` | `session` | ast_auto | `rexhub-system` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/settings.py:60` |
| PUT | `/api/settings/icon-libraries` | `admin` | ast_auto | `rexhub-system` | 函数体调用 require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/settings.py:71` |
| GET | `/api/settings/icon-libraries/asset` | `session` | ast_auto | `rexhub-system` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/settings.py:498` |
| GET | `/api/settings/icon-libraries/cover` | `session` | ast_auto | `rexhub-system` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/settings.py:505` |
| GET | `/api/settings/icon-libraries/info` | `session` | ast_auto | `rexhub-system` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/settings.py:553` |
| GET | `/api/settings/icon-libraries/preview` | `session` | ast_auto | `rexhub-system` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/settings.py:382` |
| GET | `/api/settings/icon-libraries/thumb` | `session` | ast_auto | `rexhub-system` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/settings.py:483` |
| GET | `/api/settings/moreplay` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/core/moreplay_routes.py:586` |
| PUT | `/api/settings/moreplay` | `admin` | ast_auto | `rexhub-media` | 函数体调用 require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/core/moreplay_routes.py:592` |
| GET | `/api/settings/moviepilot` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=['require_session'], body=[]） | 路由级 APIRouter(dependencies=[Depends(require_session)]) 已要求登录；额外管理员要求见 auth 列。 | `server/api/app/core/moviepilot_routes.py:99` |
| PUT | `/api/settings/moviepilot` | `admin` | ast_auto | `rexhub-media` | Depends(require_admin)；需管理员权限 | 路由级 APIRouter(dependencies=[Depends(require_session)]) 已要求登录；额外管理员要求见 auth 列。 | `server/api/app/core/moviepilot_routes.py:1005` |
| GET | `/api/settings/network` | `session` | ast_auto | `rexhub-system` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 仅登录可读（require_user）；_network_public 只返回 proxyUrl host:port（_proxy_host_port 剥掉账密）与开关/GitHub 配置状态。 | `server/api/app/core/conn_settings_routes.py:732` |
| PUT | `/api/settings/network` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 |  | `server/api/app/core/conn_settings_routes.py:741` |
| POST | `/api/settings/network/flare-test` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 |  | `server/api/app/core/conn_settings_routes.py:860` |
| POST | `/api/settings/network/test` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 |  | `server/api/app/core/conn_settings_routes.py:803` |
| GET | `/api/settings/p115` | `session` | ast_auto | `rexhub-pan` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 仅登录可读（require_user）；_p115_public 默认 include_cookie=False，不返回完整 Cookie 明文，只返回 hasCookie 与 cookieHint；PUT 才 include_cookie 且需 admin。 | `server/api/app/core/conn_settings_routes.py:272` |
| PUT | `/api/settings/p115` | `admin` | ast_auto | `rexhub-pan` | Depends(require_admin)；需管理员权限 |  | `server/api/app/core/conn_settings_routes.py:431` |
| POST | `/api/settings/p115/folders` | `admin` | ast_auto | `rexhub-pan` | Depends(require_admin)；需管理员权限 |  | `server/api/app/core/conn_settings_routes.py:510` |
| POST | `/api/settings/p115/qrcode/complete` | `admin` | ast_auto | `rexhub-pan` | Depends(require_admin)；需管理员权限 |  | `server/api/app/core/conn_settings_routes.py:384` |
| POST | `/api/settings/p115/qrcode/start` | `admin` | ast_auto | `rexhub-pan` | Depends(require_admin)；需管理员权限 |  | `server/api/app/core/conn_settings_routes.py:336` |
| POST | `/api/settings/p115/qrcode/status` | `admin` | ast_auto | `rexhub-pan` | Depends(require_admin)；需管理员权限 |  | `server/api/app/core/conn_settings_routes.py:362` |
| GET | `/api/settings/p115/status` | `session` | ast_auto | `rexhub-pan` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/core/conn_settings_routes.py:282` |
| POST | `/api/settings/p115/validate` | `admin` | ast_auto | `rexhub-pan` | Depends(require_admin)；需管理员权限 |  | `server/api/app/core/conn_settings_routes.py:528` |
| GET | `/api/settings/p2psearch` | `session` | ast_auto | `rexhub-search` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/search/p2psearch_routes.py:36` |
| PUT | `/api/settings/p2psearch` | `admin` | ast_auto | `rexhub-search` | Depends(require_admin)；需管理员权限 |  | `server/api/app/search/p2psearch_routes.py:43` |
| GET | `/api/settings/resource-db` | `session` | ast_auto | `rexhub-system` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） | 仅登录可读（require_user）；普通用户 GET 时 dsn 被置为空串 "" 而非明文/部分掩码，admin 才返回完整 DSN；PUT 仅管理员。 | `server/api/app/core/db_settings_routes.py:115` |
| PUT | `/api/settings/resource-db` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | PUT 需管理员（require_admin）；修改 DSN 后立即 close_pool 重建连接池。 | `server/api/app/core/db_settings_routes.py:129` |
| GET | `/api/settings/resource-db/backups` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | 数据库备份/恢复/连通测试全部 require_admin；业务失败部分场景仍返回 HTTP 200 + Envelope(ok:false)。 | `server/api/app/core/db_settings_routes.py:153` |
| POST | `/api/settings/resource-db/backups/export` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | 数据库备份/恢复/连通测试全部 require_admin；业务失败部分场景仍返回 HTTP 200 + Envelope(ok:false)。 | `server/api/app/core/db_settings_routes.py:166` |
| POST | `/api/settings/resource-db/backups/import` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | 数据库备份/恢复/连通测试全部 require_admin；业务失败部分场景仍返回 HTTP 200 + Envelope(ok:false)。 | `server/api/app/core/db_settings_routes.py:179` |
| GET | `/api/settings/resource-db/backups/progress` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | 数据库备份/恢复/连通测试全部 require_admin；业务失败部分场景仍返回 HTTP 200 + Envelope(ok:false)。 | `server/api/app/core/db_settings_routes.py:157` |
| POST | `/api/settings/resource-db/backups/upload-import` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | 数据库备份/恢复/连通测试全部 require_admin；业务失败部分场景仍返回 HTTP 200 + Envelope(ok:false)。 | `server/api/app/core/db_settings_routes.py:196` |
| POST | `/api/settings/resource-db/test` | `admin` | ast_auto | `rexhub-system` | Depends(require_admin)；需管理员权限 | 数据库备份/恢复/连通测试全部 require_admin；业务失败部分场景仍返回 HTTP 200 + Envelope(ok:false)。 | `server/api/app/core/db_settings_routes.py:146` |
| GET | `/api/settings/tmdb` | `public` | manual_review | `rexhub-system` | 参数 _user 仅 Depends(get_optional_user) 可选识别用户，不强制登录；_tmdb_public 只返回 configured/apiKeyHint（前后 4 位提示），匿名与登录返回相同公开结构。 |  | `server/api/app/core/conn_settings_routes.py:199` |
| PUT | `/api/settings/tmdb` | `session` | ast_auto | `rexhub-system` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/core/conn_settings_routes.py:208` |
| POST | `/api/settings/tmdb/test` | `session` | ast_auto | `rexhub-system` | 仅登录可读：require_user 鉴权（Depends=['require_user'], body=[]） |  | `server/api/app/core/conn_settings_routes.py:227` |
| GET | `/api/settings/web-search` | `admin` | ast_auto | `rexhub-media` | Depends(require_admin)；需管理员权限 |  | `server/api/app/search/web_search_routes.py:40` |
| PUT | `/api/settings/web-search` | `admin` | ast_auto | `rexhub-media` | Depends(require_admin)；需管理员权限 |  | `server/api/app/search/web_search_routes.py:46` |
| GET | `/api/shortdrama/brand/{filename}` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/shortdrama.py:829` |
| GET | `/api/shortdrama/search` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/shortdrama.py:848` |
| GET | `/api/shortdrama/settings` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/shortdrama.py:758` |
| PUT | `/api/shortdrama/settings` | `admin` | ast_auto | `rexhub-media` | 函数体调用 require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/shortdrama.py:771` |
| GET | `/api/shortdrama/sites` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/shortdrama.py:621` |
| POST | `/api/shortdrama/test` | `admin` | ast_auto | `rexhub-media` | 函数体调用 require_admin（内部先验会话再校验 is_admin，非管理员 403）；需管理员权限 |  | `server/api/app/rexhub/routers/shortdrama.py:810` |
| GET | `/api/shortdrama/{site}/catalog` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/shortdrama.py:924` |
| GET | `/api/shortdrama/{site}/categories` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/shortdrama.py:900` |
| GET | `/api/shortdrama/{site}/episodes/{episode_id}/play` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/shortdrama.py:1140` |
| GET | `/api/shortdrama/{site}/episodes/{episode_id}/stream` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） | 常规需登录（函数内 require_session），但查询参数 token 若通过短期 HMAC verify_stream_token 校验则直接以签名 uid 作为播放者、免 Cookie 会话；响应清单内分片地址统一换签名 token。 | `server/api/app/rexhub/routers/shortdrama.py:1185` |
| GET | `/api/shortdrama/{site}/lists` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/shortdrama.py:980` |
| GET | `/api/shortdrama/{site}/rank` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/shortdrama.py:1047` |
| GET | `/api/shortdrama/{site}/search` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/shortdrama.py:960` |
| GET | `/api/shortdrama/{site}/series/{series_id}` | `session` | ast_auto | `rexhub-media` | 仅登录可读：require_session 鉴权（Depends=[], body=['require_session']） |  | `server/api/app/rexhub/routers/shortdrama.py:1088` |
| GET | `/health` | `public` | manual_review | `rexhub-server` | 健康检查无需认证；公开返回 ok/service/rexhub_version/meta_db/phase。 |  | `server/api/app/main.py:264` |
