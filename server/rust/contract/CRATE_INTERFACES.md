# RexHub Rust 已冻结跨 Crate 接口契约与编译约定

> 本文件是各并行 agent 与后续集成工作的**准确接口事实源**。凡已完成并测试通过的 crate 接口以本文件为准；调用方不得擅自改动这些 crate 的公共接口。

## 0. 编译与测试安全纪律

- 所有测试必须用 `tempfile::tempdir()` 和 `CoreState::init_with_paths(AppPaths::for_test(temp))`，**绝不读写真实 `server/data/meta.db`、真实 `server/data/rexhub/*.json`、真实 `server/backups`**。
- 测试 HTTP 上游一律使用本地 `127.0.0.1:0` mock server（测试结束 `httpd.shutdown()`/client drop 干净，不泄漏 socket）；禁止在单测中请求真实 115、AVDB、NAS 服务。Rust 测试进程内不要用全局 `std::env::set_var`（Rust 2024 unsafe），路径通过 `AppPaths::for_test` / `CoreState` 注入。
- 严禁杀本机正在运行的 8020（Python API）/3020（Web）进程；严禁 git commit、发版或改 NAS。
- **Core 相关 crate 共享 target**：`/tmp/rexhub-target-core`，`CARGO_BUILD_JOBS=3`。遇到 `Blocking waiting for file lock on build directory` 属正常文件锁排队，Shell timeout 设 `600000ms` 等待，绝不 kill cargo、不自行改回独立 target（防止重复编译数百 crate 与并发链接耗尽 16GB 内存）。
- `cargo clippy` 必须加 `--color never` 以便主控 grep 解析（直接 grep ANSI 日志会漏 error）；要求 `--all-targets -- -D warnings` 通过。`cargo test` 加 `--offline`（所有依赖已 fetch 且锁在 Cargo.lock；各 crate 只引用根 `[workspace.dependencies]` 已有的依赖名，不要改根 `Cargo.toml`）。

## 1. `rexhub-core`（已完成：23 测试通过，clippy `-D warnings` 通过）

根 re-export：`ApiError`, `ApiResult`, `AppPaths`, `SettingsStore`, `CoreState`。
公开模块：`auth, avdb, config, db, error, http, json_store, paths, pg, rate_limit, response, serde_util, settings, sse, ssrf, state`。

### `error`
- `pub type ApiResult<T> = Result<T, ApiError>;`
- `pub struct ApiError { pub status: http::StatusCode, pub detail: serde_json::Value, pub headers: Vec<(String, String)> }`
- 构造：`ApiError::new(status, detail: impl Into<String>)`、`json(status, Value)`、`with_header(self, k, v)`；`bad_request / unauthorized / forbidden / not_found / conflict / unprocessable / internal / bad_gateway / service_unavailable / too_many_requests(detail: impl Into<String>)`；`detail_str(&self) -> Option<&str>`；`sanitize_reqwest_error(&reqwest::Error) -> String`。
- `IntoResponse` 自动输出 `{"detail": detail}` + `self.headers`；`From<sqlx::Error>`（500，不泄露 SQL）、`From<reqwest::Error>`（502 去 query）。返回非 500 业务错误时显式构造 `ApiError`，不要直接 `?` 落 500。

### `CoreState`（Clone）
pub 字段（也有同名方法 `paths()` 等返回引用）：`paths: AppPaths, sqlite: SqlitePool, settings: SettingsStore, pg: PgRegistry, http: HttpManager, json: JsonStore, rate_limit: RateLimiter, auth: AuthService`。
- `CoreState::init() -> anyhow::Result<Self>`（读环境 `AppPaths::from_env()`，内部 `init_sqlite` + 配置播种 + `prune_sessions`；不启 Flare monitor、不主动连 PG/外网）。
- `CoreState::init_with_paths(paths: AppPaths) -> anyhow::Result<Self>`。
- `resource_pg(&self) -> ApiResult<sqlx::PgPool>`（未配置 503 `"请先在设置中启用并填写资源库 DSN"`）；`bitmagnet_pg(&self) -> ApiResult<sqlx::PgPool>`（503 `"请先在设置中启用并填写 Bitmagnet 库 DSN"`）；`library_dict(&self) -> Value`。

### `AppPaths`
字段（pub）：`root, config_dir, maps_dir, data_dir, rexhub_data_dir, meta_db, presets_dir, backups_dir, extract_dir`（PathBuf）。
- `from_env()`（root 优先级：`REXHUB_APP_ROOT` -> `/app/config/app.json` 存在则 `/app` -> cwd 向上找含 `config/app.json` 的目录即 `server/`）；环境覆盖：`REXHUB_DATA_DIR`、`SNS_META_DB`、`REXHUB_P115_EXTRACT_DIR`、`SNS_CONFIG`（config loader 内）。
- `for_test(root: &Path) -> Self`（不读环境变量，派生 `root/data/meta.db` 等；注意测试需要真实 maps 时用 `.with_mut(|p| p.maps_dir = PathBuf::from("/Volumes/vol1T/project/RexHub/server/maps"))` 只读指向仓库 maps）。
- `for_root(root, data_dir, meta_db)`、`config_path()`、`local_config_path()`、`network_json_path()`、`with_mut(f)`。
- `config` 模块：`load_config(&paths) -> Value`（app.json + app.local.json 深合并，数组整体覆盖；`SNS_CONFIG` 单文件语义）、`seed_settings_from_config(store, &paths, force_default)`。

### `SettingsStore`（Clone）
- `get(&self, key: &str) -> ApiResult<Option<Value>>`（3s TTL、上限 128、返回新对象）
- `get_dict(&self, key: &str) -> Value`（非 dict/缺失返回 `{}`）
- `put(&self, key: &str, value: Value) -> ApiResult<Value>`：**返回写入的 value 本身**
- `update<F>(&self, key: &str, f: F) -> ApiResult<Value> where F: FnOnce(Value)->Value + Send`（`BEGIN IMMEDIATE` 事务防丢字段；非 dict 旧值传 `{}` 给闭包，返回新 value）
- `subscribe(&self) -> broadcast::Receiver<String>`、`invalidate_cache(&self, key: Option<&str>)`、常量 `RESOURCE_DB_KEY="resource_db"`, `BITMAGNET_DB_KEY="bitmagnet_db"`, `LIBRARY_KEY="library"`。

### `PgRegistry`（Clone）
- `generation(&self) -> u64`（建池/换池/失效递增；search 查询缓存 key 必须包含此代次防跨 DSN 串缓存）、`pool_generation(&self, setting_key) -> u64`
- `pool(&self, store: &SettingsStore, setting_key: &str) -> Result<Option<sqlx::PgPool>, ApiError>`（`enabled` 为真且 DSN 非空才返回 Some；`connect_lazy_with` 惰性连；资源库 max14/min1/acquire60s、BM max8/min1/acquire30s/statement_timeout 20s；DSN 变自动换池后台关闭旧池）
- `pool_for_dsn(&self, dsn: &str, max_connections: u32, statement_timeout_ms: u64) -> Result<PgPool, ApiError>`（按 DSN 缓存多库池）
- `invalidate_dsn(&self, dsn)`、`invalidate_setting(&self, key)`、`close_all(&self)`
- 自由函数 `dsn_from_config(key, &val) -> Option<String>`、`enabled_in_config(&val) -> bool`、`sqlx_pool_close_in_background(pool)`。

### `HttpManager`（Clone）与 `HttpClientOptions`
- `HttpClientOptions` 字段（Clone+Eq+Hash）：`proxy_url: Option<String>, timeout_secs: u64, read_timeout_secs: Option<u64>, connect_timeout_secs: Option<u64>, follow_redirects: bool, max_redirects: usize, user_agent: Option<String>`；builder：`with_proxy`, `with_timeout_secs`, `with_read_timeout_secs`, `with_connect_timeout_secs`, `with_redirects(bool, usize)`, `with_user_agent`。
- `HttpManager::client(&self, opts) -> reqwest::Client`（`trust_env=false` 语义 `.no_proxy()`，仅显式 `proxy_url` 生效，默认 `follow_redirects=false`；64 配置缓存）、`default_client()`、`proxy_url(&store, &json, &paths).await -> Option<String>`（主源 `library` settings `proxyEnabled/proxyUrl`，回退 `network.json` 的 `proxy`）、`outbound_client(...)`（带代理 + follow_redirects=true）。`normalize_proxy_url(&str) -> String`。

### `JsonStore`（Clone）
- `read_value(&self, path: &Path) -> Option<Value>`、`read_json<T: DeserializeOwned>`、`write_value(&self, path, &Value) -> io::Result<()>`、`write_json<T: Serialize>`
- `update_value<F: FnOnce(Value)->Value>(&self, path, default: Value, f: F) -> io::Result<Value>`、`update_value_async`（f 需 `Send + 'static`）、`read_value_async` / `write_value_async`
- 自动 `.lock` 文件 flock（锁文件名即 `"{path}.lock"`）+ tmp 0600 + rename。**不要在已手动持同文件 flock 时嵌套调用这些方法**（会自死锁）。

### `RateLimiter`
- `hit(&self, scope, key, limit: i64, window_secs: i64).await -> RateLimitDecision`（`BEGIN IMMEDIATE` + `rate_limit_hits` 表，失败回退内存窗口）；`check`（只查不记）。
- `RateLimitDecision { pub allowed: bool, pub retry_after_secs: i64 }`，超限 `return Err(dec.to_api_error())` 得 429 `{"detail":"操作过于频繁，请稍后再试"}` + `Retry-After`。

### `AuthService`（`state.auth`）
- `AuthUser { pub id: i64, pub username: String, pub is_admin: bool, pub created_at: Option<String> }`
- 常量：`COOKIE_NAME="sns_session"`, `API_TOKEN_PREFIX="rxh_"`, `SESSION_DAYS=30`, `BCRYPT_MAX_BYTES=72`。
- `token_from_headers(&headers) -> String`（Cookie `sns_session` > Bearer）、`user_from_token(&raw).await -> ApiResult<Option<AuthUser>>`（先 session 后 `rxh_` Key，60s 节流更新 `last_used_at`）。
- `require_session(&headers).await -> ApiResult<AuthUser>`（401 `"登录已过期，请重新登录"`）；`require_session_with(&headers, "未登录").await`（401 `"未登录"`，对应 `auth/routes.py` 的 `require_user`）；`require_admin(&headers).await`（基于 `require_session` 文案 + 403 `"需要管理员权限"`；若要 `"未登录"` 文案先调 `require_session_with` 再手动判 `is_admin`）。
- `hash_token(&raw) -> String`、`AuthService::hash_token_hex(&str)`、`AuthService::generate_token() -> String`（43 字符）、`now_utc_sql()`、`add_days_sql(days)`、`validate_username(&s) -> Result<(), String>`、`validate_password(&s) -> Result<(), String>`（中文文案）。
- **`hash_password(pw).await -> Result<String, String>`（async）**、**`verify_password(pw, hashed).await -> bool`（async 必须 await）**。
- `create_session(user_id, days).await`、`revoke_session(&raw).await`、`prune_sessions().await`、`user_count().await`。

### `response` / `serde_util` / `sse`
- `rexhub_core::response::{envelope, envelope_parts, envelope_response, raw_json_response, json_response, ApiJson, ApiJsonRejection, validation_detail}`（注意 `ApiJson` 在 `response` 模块，不在根 re-export）：
  - `envelope(data)` = `{"data":data,"message":"ok","status":200}`；`envelope_parts(data, message, status)`；`json_response(StatusCode, Value)` 自定义状态码；`validation_error_response(detail: &str, errors: Vec<Value>) -> Response`（顶层 `{"detail":..., "errors":[...]}` 422，用于 query/path 参数校验；注意 `ApiError` 只会输出 `{"detail": self.detail}`，不要把带 `errors` 的完整 body 传给 `ApiError::json`）。
  - `ApiJson<T>(pub T)`：body extractor，拒绝返回 `ApiJsonRejection`（`IntoResponse` 输出 422 `{"detail":"中文","errors":[{"loc":["body",...],"type":...,"msg":...}]}`）；`ApiJsonRejection::validation(detail: &str, errors: Vec<Value>) -> Self`。
- `serde_util::{QueryMap, parse_python_bool, parse_i64, parse_u64, parse_f64, opt_string, lenient_bool, opt_lenient_bool, lenient_i64, opt_lenient_i64, opt_lenient_u64, opt_lenient_f64, opt_lenient_string}`：
  - handler query 推荐参数写 `raw: axum::extract::RawQuery` + `let q = QueryMap::from_raw_query(&raw);`（方法 `get/get_non_empty/get_string/get_i64/get_i64_or/get_bool/get_bool_or/get_all/contains_key`），避免 axum Query 英文 422 且支持首值语义与宽松 bool/int。

### `sse`
- `sse_data_json(&Value) -> Bytes`（`data: <紧凑JSON>\n\n`）、`sse_ping() -> Bytes`（`: ping\n\n`）、`sse_headers()`（`text/event-stream; charset=utf-8`, `no-cache`, `x-accel-buffering: no`, `keep-alive`）。

### `ssrf`
- `is_public_ip(IpAddr) -> bool`（精确对齐 Python 3.12 `ipaddress.is_global`，含组播 `is_global=True` 行为；若业务需更严自行加 `!ip.is_multicast()`）
- `resolve_public_host(host, port, allow_private).await -> Result<Vec<SocketAddr>, String>`（全 IP 必须 public）
- `build_pinned_client(host, &addrs, timeout_secs) -> reqwest::Client`（固定 IP 解析防 TOCTOU，保留 Host/SNI，禁代理不重定向）

### `avdb`（Search 与 Media 共用）
- 常量：`AVDB_KEY="avdb"`, `TORRENTS_PATH="/api/v1/articles/torrents"`, `TORRENT_LIMIT_MAX: i64 = 48`, `LIST_TTL_SECS=300` 等。
- `AvdbClient::new(&CoreState)` / `from_parts(SettingsStore, HttpManager)`，Clone：
  - `get_config(include_secrets).await -> AvdbConfig`（serde camelCase：`enabled, baseUrl, timeoutSec, note, hasApiKey, tokenPageUrl, apiKey?`；未配 baseUrl 时 `enabled=true, baseUrl=""`）
  - `request_json(&self, path, Option<&Value>).await -> Result<Value, ApiError>`（AvdbError 已映射为 502 `{"detail":...}`，`detail_str()` 可提取文本）、`request_json_timeout(..., timeout_sec: f64)`、`request_bytes(...)`（8MiB 上限）
  - `probe(base_url, api_key, Option<f64>).await -> Value`、`health().await -> Value`（`{ok, configured, baseUrl, message}`）
  - `fetch_raw_torrents(keyword).await -> Result<Vec<Value>, ApiError>`（5min 缓存）、`fetch_torrents(keyword, page, limit, exact).await -> Result<Value, ApiError>`（裸 JSON `{keyword, exact, page, total, items, hasMore}`）
- 自由函数：`get_config(&store, include_secrets)`、`request_json_with_cfg(&http, &cfg, path, params, timeout_opt)`、`request_bytes_with_cfg(...)`、`probe_with_http(...)`、`norm_torrent(&Value)->Value`、`dedupe_torrents(Vec<Value>)->Vec<Value>`、`torrent_numbers(&str)->Vec<String>`、`exact_torrents_from_raw(&[Value], &str)->Vec<Value>`、`normalize_base(&str)->String`、`avdb_error(msg)->ApiError`。

---

## 2. `rexhub-drive115` 纯算法层（已完成：182 契约向量 + 484 本地向量全过，clippy 通过）

模块：`constants`, `crypto`, `pickcode`。

### `pickcode`
- 常量 `ALPHABET, DEFAULT_STABLE_POINT="0000", DEFAULT_PREFIX="a"`。
- `b36encode(n: impl Into<BigInt>) -> String`、`b36decode(&str) -> Result<BigInt, PickcodeError>`
- `get_stable_point(&str) -> Result<String, _>`、`is_valid_pickcode(&str) -> Result<bool, _>`、`pickcode_to_id(&str) -> Result<BigInt, _>`
- `id_to_pickcode(id: impl Into<BigInt>, stable_point: &str, prefix: &str) -> Result<String, _>`（prefix `""` 默认）
- `to_id(&str) -> Result<BigInt, _>`、`to_id_from_int`；`to_pickcode(value: &str, stable_point: &str, prefix: &str)`、`to_pickcode_from_int(id, stable_point, prefix)`。

### `crypto`
- `UploadParams { pub k_ec: String }`；`UploadPayload { pub params: UploadParams, pub data: Vec<u8>, pub mutated_payload: BTreeMap<String,String>, pub form_plaintext: String }`。
- `pad`/`unpad`/`aes_cbc_encrypt`/`aes_cbc_decrypt`（自定义填充：16 倍数不补，unpad 只剥 1..15；decrypt 截断到 16 倍数）；`ecdh_aes_encrypt` / `_with_key_iv`（纯 AES-CBC 无 LZ4）；`ecdh_aes_decrypt` / `_with_key_iv`（AES 解密后自定义 LZ4 容器解压）；`content_maybe_decrypt(&[u8]) -> Result<Vec<u8>, CryptoError>`（明文 JSON 直接返回，否则解密）。
- `lz4_block_decompress(src, max_out)`、`lz4_decompress(src)`（自定义 `[u16_le len][raw block]` 容器纯 Rust 解码）。
- `rsa_encrypt(&[u8])` / `rsa_encrypt_with_rand_key(data, rand_key)`（返回 **base64 ASCII 字节 Vec<u8>**）、`rsa_decrypt` / `_with_rand_key`（按上游 `pow(c,e,n)` 解服务端签名数据，失败返回 Err）、`rsa_gen_key`、`generate_rsa_rand_key() -> [u8;16]`、`rsa_encrypt_with_pubkey` / `rsa_decrypt_with_pubkey`。
- `ecdh_encode_token(timestamp: u32, pubkey: Option<&[u8]>) -> Result<String, _>`（确定性 30 字节公钥布局编码 base64）、`ecdh_decode_token`。
- `generate_ecdh_pair() -> Result<(Vec<u8> pubkey30, Vec<u8> secret), _>`、`ecdh_shared_secret` 等。
- `python_quote_plus(&str)`、`python_urlencode(&[(String,String)])`（Python `quote_plus` 精确规则：`~` 保留、`*`/`!` 编码、空格 `+`）、`make_upload_payload(&BTreeMap<String,String>) -> Result<UploadPayload, _>`、`make_upload_payload_at(..., timestamp: i64)`。

### 115 上传与直链协议要点（来自网络客户端调研报告，实现 HTTP 客户端时直接参考）
- **上传路线**：有 `user_id`（UID 数值）+ `user_key`（从 Cookie/接口获取）走 `uplb.115.com` 加密上传；RexHub `P115Client.upload_file(path, pid, filename, partsize=-1, timeout=600)` 使用该路线。
  - SHA1 大写 hex（空文件 `DA39A3EE5E6B4B0D3255BFEF95601890AFD80709`）；`target`：`pid` 字符串以 `U_`/`S_` 开头直接用，否则 `pid=to_id` 后普通 `U_1_{pid}`。
  - `POST https://uplb.115.com/4.0/initupload.php`，UA `Mozilla/5.0 115disk/{appversion} 115Browser/{appversion} 115wangpan_android/{appversion}`，Content-Type `application/x-www-form-urlencoded`；payload 字段 `fileid, filename, filesize, target, path, userid, userkey, appid:0, sign_key:"", sign_val:"", topupload:"true", appversion`；用 `make_upload_payload` -> query `k_ec`（params）+ body `data`（二进制）。
  - 响应 `ecdh_aes_decrypt(content)` 后 JSON 解析（顶层 `status`）：`status==7` 读 `[sign_check start..end]` 字节算 SHA1 大写 hex 作 `sign_val` 带 `sign_key` 重新 init；`status==2` 秒传成功返回 `pickcode`（id = `pickcode_to_id`）；`status==1` 取 `bucket, object, callback{callback,callback_var}, pickcode` 上传 OSS。
  - STS：`GET https://uplb.115.com/3.0/gettoken.php`（内存缓存到快过期）；OSS PUT `https://{bucket}.{endpoint}/{object}`（endpoint 默认 `oss-cn-shenzhen.aliyuncs.com`），headers `x-oss-callback: base64(callback.callback)`、`x-oss-callback-var: base64(callback.callback_var)`、`x-oss-security-token`、`date`(GMT)、`authorization: OSS {AccessKeyId}:{base64(HMAC-SHA1(stringToSign))}`，stringToSign 为 OSS V1 规则 `PUT\n{content-md5}\n{content-type}\n{date}\n{排序 x-oss-* 行}\n/{bucket}/{object}`。大文件分片走 OSS multipart（最小 100KB，partsize=-1 在 RexHub 指自动/整片策略，读 p115oss 确认 partsize 语义）。
- **直链 `download_url`**：RexHub `pan115.play_url` 调用 `client.download_url(pickcode, user_agent=ua, app="web")`（返回带 `headers` 属性 URL 对象）。常见 Web/App 路线：
  - `download_url_web`：`POST https://webapi.115.com/files/download`（Cookie），表单 `data = rsa_encrypt(json({"pickcode": p})).decode()`；响应先 `json_maybe_decrypt_loads` 再对内部 `data` 字段 `rsa_decrypt` -> JSON -> `data["file_url"]`（注意更新响应 `Set-Cookie` 里的 UID 到下载 headers）。
  - App 路线：`proapi.115.com/...` 双层加密 body（`{"data": rsa_encrypt(json) }` 经 urlencode 再 `ecdh_aes_encrypt`）+ query `k_ec=ecdh_encode_token(0)`，响应解密后 `rsa_decrypt` 内部 `data`。
  - 直链 URL query `f` 参数控制请求头要求（`f=1` UA 必须与解析时一致；`f=3` UA + 直链接口响应 Cookie），返回给客户端 `{url, headers, expires_in}` 时务必附带要求的 headers 与 UA（RexHub `play_url` 已默认补 UA）。

### HTTP 协议客户端扩展（已完成：新增 12 个本地 mock 集成测试，总计 19 测试全过，clippy `--all-targets -- -D warnings` 零告警）

根 re-export：`P115Client`, `P115ClientConfig`, `DownloadUrl`, `P115Endpoints`, `P115Error`, `P115Result`, `UploadOptions`, `UploadResult`（其余类型/函数见对应公开模块）。
新增模块：`client, cookies, endpoints, errno, error, files, offline, share, account, upload, qr, stable, oss`（原 `constants, crypto, pickcode` 未改动）。

- **`P115Error` / `P115Result<T>`**（`error` 模块）：`pub type P115Result<T> = Result<T, P115Error>;`。变体：`Message(String)`, `Network(String)`, `Http { status: u16, message: String }`, `Api { errno: Option<i64>, message: String, raw: Value }`, `CircuitOpen { retry_after_secs: u64 }`（中文文案含「风控冷却」「验证」）, `Crypto(String)`, `Decode(String)`, `Io(std::io::Error)`；方法 `errno() -> Option<i64>`, `is_risk_control() -> bool`（911 或 CircuitOpen）, `is_auth_error() -> bool`。
- **`P115Endpoints`**（`endpoints`，`Clone+Debug+PartialEq+Eq+Serialize+Deserialize`，`Default` 为真实域名）：pub String 字段 `webapi, uplb, proapi, qrcode, passport, lixian, download, clouddownload, my, oss_endpoint`（`lixian` 默认 `https://115.com` 用于 `/web/lixian/` 与 `/?ct=offline&ac=space`；`download` 默认 `https://webapi.115.com` 用于 `/files/download`；`oss_endpoint` 默认 `http://oss-cn-shenzhen.aliyuncs.com`）。
  - `P115Endpoints::for_base(base: impl Into<String>) -> Self`（全部 base URL 指向同一 mock 源）、`P115Endpoints::join(base: &str, path: &str) -> String`。
- **`P115ClientConfig`**（`Clone`，`Default`）：字段 `cookie: String, endpoints: P115Endpoints, paths: Option<AppPaths>, http_client: Option<reqwest::Client>, max_concurrency: usize(默认8), min_request_interval: Duration(默认80ms), risk_cooldown: Duration(默认60s), timeout: Duration(默认20s), max_retries: u32(默认2，仅 GET/HEAD 对 5xx/网络错误重试), user_agent: String(默认 Chrome UA), share_page_interval: Duration(默认200ms), offline_request_gap: Duration(默认400ms), download_data_decrypt: Option<Arc<dyn Fn(&[u8]) -> P115Result<Vec<u8>> + Send + Sync>>(仅测试注入；生产保持 None 即用 crypto::rsa_decrypt)`。
  - builder：`with_endpoints`, `with_paths(AppPaths)`, `with_http_client(reqwest::Client)`, `with_min_request_interval(Duration)`, `with_risk_cooldown(Duration)`, `with_max_concurrency(usize)`, `with_timeout(Duration)`, `with_max_retries(u32)`。
- **`P115Client`**（`Clone` 内部 `Arc` 共享；自建 `reqwest::Client` 用 `.no_proxy()`（trust_env=false）且不启用 `cookie_store`，Cookie 由自身 jar 合并响应 `Set-Cookie` 后注入 `Cookie` header）：
  - 构造/凭据：`new(cookie: &str) -> P115Result<Self>`, `with_config(P115ClientConfig) -> P115Result<Self>`, `from_core(&CoreState, cookie: &str) -> P115Result<Self>`, `endpoints(&self) -> &P115Endpoints`, `stable_kv(&self) -> &StableKv`, `set_cookie(&self, &str)`（合并）, `cookie_string(&self) -> String`, `cookies_map(&self) -> BTreeMap<String, String>`, `cookie_value(&self, key: &str) -> String`, `uid(&self) -> String`, `user_id(&self) -> P115Result<String>`（纯数字 UID）, `user_agent(&self) -> String`, `set_user_agent(&self, &str)`。
  - 风控/低层请求：`cooldown_remaining_secs(&self) -> Option<u64>`, `clear_cooldown(&self)`；`get_json(&self, url: &str, query: &[(String, String)]) -> P115Result<Value>`、`post_form_json(&self, url: &str, query: &[(String, String)], form: &[(String, String)], extra_headers: &[(String, String)]) -> P115Result<Value>`（均支持 `content_maybe_decrypt`/明文 JSON，返回未 `check_response` 的原始 Value；errno/errcode 911 会自动触发熔断，冷却期内所有请求不发网络直接 Err `CircuitOpen`）。非幂等 POST/PUT 绝不盲目重试。
  - stable point / userkey：`user_key(&self) async -> P115Result<String>`（KV -> `GET /files/uploadinfo` -> 存 KV），`pickcode_stable_point(&self) async -> P115Result<String>`（KV -> 根目录 `files` 首条 `pc` -> 提取 4 字符存 KV），`upload_info(&self) async -> P115Result<Value>`，`normalize_pickcode(&self, &str) async -> P115Result<String>`。
  - **目录与文件**（写操作返回 check 后的原始 `Value`）：
    - `list_files(&self, path_or_pid: &str, offset: u64, limit: u64) -> P115Result<FileList>`（`limit` 默认/夹紧到 1..=1150；`o=user_ptime, asc=0, show_dir=1`）
    - `list_files_with(&self, path_or_pid: &str, opts: ListFilesOptions) -> P115Result<FileList>`（`ListFilesOptions { offset, limit, show_dir, order, asc, aid, extra_query }`）
    - `list_files_raw(&self, path_or_pid: &str, extra_query: &[(String, String)]) -> P115Result<Value>`
    - `FileList { cid, offset, total, count, items: Vec<FileItem>, raw: Value }`；`FileItem { id, cid: Option<String>, fid: Option<String>, pid, aid, name, is_dir, size, pickcode, sha1, updated_at, raw: Value }`（`raw` 原样保留 `fid/pid/aid/n/s/pc/u/fc/isf` 等所有原始键）。
    - `mkdir(&self, pid: &str, name: &str)`（POST `/files/add` 表单 `pid, cname`，含 `pan115` 名称校验）；`rename(&self, fid: &str, name: &str)`、`batch_rename(&self, pairs: &[(String, String)])`（POST `/files/batch_rename` 表单 `files_new_name[{fid}]`）；`move_files(&self, ids: &[String], pid: &str)`（`/files/move` `fid[i], pid`）；`copy_files(&self, ids: &[String], pid: &str)`（`/files/copy` `fid[i], pid`）；`delete_files(&self, ids: &[String])`（POST `/rb/delete` `fid[i]`）；`file_info(&self, file_id: &str)`（GET `/files/get_info?file_id=`）。
  - **直链**：
    - `download_url(&self, pickcode: &str, user_agent: &str, app: &str) -> P115Result<DownloadUrl>`（`app="web"`/`""`/`"desktop"`/`"aps"` 走 Web RSA `/files/download`；`"web2"`/`"video"` 走 `/?ct=download&ac=video`；其它走 proapi App 路线）。`DownloadUrl { url: String, headers: BTreeMap<String, String>, expires_in: i64, file_id: Option<String>, file_name: Option<String>, file_size: Option<u64>, pickcode: String }`：`headers` 含 `"User-Agent"`（UA 非空则用传入 UA，否则用 client UA），Set-Cookie 匹配 `CRE_SET_COOKIE`（`[0-9a-f]{32}=[0-9a-f]{32}.*`，与 Python 一致）时写入 `"Cookie"`，`f=3` 且无匹配 Set-Cookie 时回退当前 Cookie 串；`expires_in` 由 URL `t` 计算。
    - `play_url(&self, pickcode: &str, user_agent: Option<&str>) -> P115Result<DownloadUrl>`（`app="web"`，缓存 key = `pickcode + UA`，提前 60s 过期余量，命中时刷新 `expires_in`）；`invalidate_play_cache(&self)`。
  - **分享**：
    - `share_info(&self, share_code: &str) -> P115Result<Value>`（GET `/share/shareinfo`）
    - `share_list(&self, share_code: &str, receive_code: &str, cid: &str, offset: u64, limit: u64) -> P115Result<Value>`（GET `/share/snap` 单页原始 Value，`data.list`/`data.count`）
    - `share_slist(&self, offset: u64, limit: u64) -> P115Result<Value>`（GET `/share/slist` 自己分享列表）
    - `share_file_ids(&self, share_code: &str, receive_code: &str) -> P115Result<Vec<String>>`（完整分页 100/页、上限 50 页、页间 `share_page_interval`（默认 200ms），`offset += items.len()`，`items.len()<100` 或 `offset>=count` 或空页停止，`fid`/`file_id`/`cid` 去重，对齐 `pan115._share_file_ids`）
    - `share_save(&self, share_code: &str, receive_code: &str, file_ids: &[String], target_cid: &str) -> P115Result<Value>`（`file_ids` 为空时自动调 `share_file_ids`；POST `/share/receive` 表单 `user_id, share_code, receive_code, file_id(逗号拼接), cid`；「无需重复接收/已经接收/已接收」软成功返回 Ok）。
  - **离线下载**（按 `app/p115/offline.py` + `pan115` 接口）：
    - `offline_sign(&self) -> P115Result<OfflineSign>`（`GET {lixian}/?ct=offline&ac=space`；`OfflineSign { sign, time, quota, quota_total, space_remain, raw }`）
    - `offline_add(&self, urls: &[String], pid: &str) -> P115Result<OfflineAddResult>`（清洗链接去重、15 条/批、先 `{lixian}/web/lixian/?ct=lixian&ac=add_task_url(s)` 带 `uid/sign/time/wp_path_id/url[i]`，失败非风控时回退 `{clouddownload}/web/`；`OfflineAddResult { ok: bool, added: usize, failed: Vec<OfflineFailure { url, message }>, info_hashes: Vec<String>, message: String }`，`ok` 对齐 Python 返回 dict 的 `ok` 字段、部分失败也通过 `Ok(result)` 返回明细，链接本身无效返回 Err）
    - `offline_list(&self, page: u64, page_size: u64) -> P115Result<Value>`（GET `{lixian}/web/lixian/?ct=lixian&ac=task_lists`）
    - `offline_delete(&self, info_hashes: &[String]) -> P115Result<Value>`（表单 `hash[i]`，lixian `task_del` -> 回退 clouddownload `/web/` `ac=task_del`）
    - `offline_clear(&self, mode: &str) -> P115Result<Value>`（`"done"`->flag 0 / `"all"`->1 / `"failed"`->2，lixian `task_clear` -> 回退 clouddownload）
  - **账号信息**：
    - `space_info(&self) -> P115Result<SpaceInfo>`（`GET {proapi}/android/user/space_info`，解析 `data.rt_space_info` 或 `data` 的 `all_total/all_used` 回退键，对齐 `pan115._extract_space`；`SpaceInfo { total: Option<i64>, used: Option<i64>, remain: Option<i64>, raw: Value }`）
    - `files_index_info(&self) -> P115Result<Value>`（`GET {webapi}/files/index_info` 原始 Value）
    - `user_info(&self) -> P115Result<UserInfo>`（`GET {proapi}/app/1.0/user/info`；`UserInfo { ok, user_id: String, username, avatar, vip_active: bool, vip_forever: bool, vip_expire: String(YYYY-MM-DD), raw: Value }`）
  - **上传**：
    - `upload_file(&self, local_path: &Path, pid: &str, filename: Option<&str>, opts: UploadOptions) -> P115Result<UploadResult>`
    - `UploadOptions { partsize: i64, timeout: Duration, endpoint: Option<String>, user_key: Option<String>, appversion: String }`（`Default`：`partsize=-1, timeout=600s, appversion="36.2.28"`；`partsize` 语义同 `p115oss`：`0` = 单次 OSS PUT，`partsize=0` 可用 `UploadOptions::single_put()`；`<0` = 自动 `determine_partsize`（最小 100KiB，>10000 片翻倍）；`>0` = `max(partsize, 100KiB)` 分片 multipart。builder：`with_partsize/with_timeout/with_endpoint`）。
    - `UploadResult { ok, state, reuse, pickcode, id, bucket, object, filesize: u64, sha1: String(大写hex), raw: Value }`（`reuse=true` 为 `status==2` 秒传，`id` 来自 `pickcode_to_id`；`status==7` 自动读 `sign_check` 区间字节算 SHA1 作 `sign_val` 带 `sign_key` 重新 init；`status==1` 走 OSS：`gettoken.php` STS 内存缓存（约 1h 且距 Expiration >5min 有效）、V1 HMAC-SHA1 签名、流式单次 PUT（`ReaderStream` 不全文件入内存）与分片 multipart `sequential=1&uploads=1` init / 每片按 partsize 分块读 + MD5/ETag 校验 / complete 带 `x-oss-callback(-var)` 和 `text/xml`；非域名 IP/localhost endpoint 自动用 path-style URL 便于本地 mock）。`partsize=0` 与分片 PUT/complete 的 OSS V1 签名均在测试中按独立 HMAC 校验通过。
  - **扫码登录**（base URL 全部走 `endpoints.qrcode` 可注入）：
    - `qr_start(&self, app: &str) -> P115Result<QrStart>`（默认 `alipaymini`，自动规范化非法 app；`GET {qrcode}/api/1.0/{app}/1.0/token/`；`QrStart { ok, uid, time: String, sign, qrcode: String /* https://yun.115.com/scan/dg-{uid} */, app, message }`）
    - `qr_status(&self, uid: &str, time: &str, sign: &str) -> P115Result<QrStatus>`（`GET {qrcode}/get/status/`；`QrStatus { ok, status: Option<i64>, status_label: String, done: bool, expired: bool, message }`）
    - `qr_complete(&self, uid: &str, app: &str) -> P115Result<QrComplete>`（`POST {qrcode}/app/1.0/{app}/1.0/login/qrcode/` 表单 `account=uid`；Cookie 按 `UID,CID,SEID,KID` 优先顺序拼接并同时 `set_cookie` 更新本客户端；`QrComplete { ok, cookie, app, user_id, message }`；`qr::qr_apps()` / `qr::normalize_qr_app` 辅助函数可用）
- **stable-point KV 路径与 Python 完全对齐**（`stable` 模块）：
  - Python `pan115.py` 中 `config.DATA_DIR` = `REXHUB_DATA_DIR`（默认 `<root>/data/rexhub`）即 Rust `AppPaths::rexhub_data_dir`，缓存目录为 `paths.rexhub_data_dir.join("p115cache")`：
    - `pickcode_stable_points_path(&AppPaths)` = `<rexhub_data_dir>/p115cache/pickcode_stable_points.json`（键 = UID 字符串，值 = 4 字符 point）
    - `userkey_stable_points_path(&AppPaths)` = `<rexhub_data_dir>/p115cache/userkey_stable_points.json`
  - 读写通过 `rexhub_core::json_store::JsonStore`（`update_value_async` / `read_value_async`）原子加 flock 写入；`StableKv` 提供 `get_stable_point/set_stable_point/get_user_key/set_user_key` async 方法与 `StableKv::from_paths(&AppPaths)`。客户端 `P115ClientConfig.paths = Some(paths)` 启用持久化 KV（`paths=None` 时退化为客户端内内存 KV），测试用 `AppPaths::for_test(tempdir)`。
- **errno / Cookie 纯函数**：
  - `errno`：`ERRCODE_HINT: &[(i64, &str)]`, `SOFT_OK_ERRCODES: &[i64] = &[0, 10008]`, `errcode_hint(i64) -> Option<&'static str>`, `is_soft_ok_code(i64) -> bool`, `errcode_of(&Value) -> Option<i64>`（依次查 `errcode, errno, error_code`），`human_error(&Value, fallback: &str) -> String`（精确对齐 `app/p115/client.py`），`check_response(&Value, fallback: &str) -> P115Result<()>`。
  - `cookies`：`normalize_cookie(&str) -> String`, `cookie_part(cookie: &str, key: &str) -> String`, `extract_uid(&str) -> String`（`UID` 数字前缀）, `require_cookie_parts(&str) -> Option<String>`。

---

## 3. `rexhub-mcp`（传输 + guide + 23 工具胶水已完成，5 测试含官方 Python 客户端 E2E、32 黄金向量全过）

公开接口（`lib.rs` re-export）：
- `McpServiceBackend` trait：`fn invoke<'a>(&'a self, op: &'a str, args: serde_json::Value) -> BoxFuture<'a, Result<Value, String>>`（`BoxFuture` 从 `rexhub_mcp::transport::BoxFuture` 导入）。错误 `Err(msg)` 会被 transport 包装成 `content[0].text = "Error executing tool {tool_name}: {msg}"`、`isError:true`（HTTP 200）；成功返回 dict 会生成 `structuredContent` + 紧凑 JSON `content`。
- `McpToolService::new(backend: Arc<dyn McpServiceBackend>) -> Self`（实现 `McpToolHandler`）。
- `default_tool_definitions() -> Vec<Value>`（返回 `contract/mcp_tools.json` 23 项完整 schema）。
- `transport::McpTransportState::new(config: McpTransportConfig, tools: Vec<Value>, handler: Arc<dyn McpToolHandler>, verify_bearer: AuthVerifier, static_token: Option<String>) -> Arc<McpTransportState>`：
  - `AuthVerifier = Arc<dyn Fn(String) -> BoxFuture<'static, bool> + Send + Sync>`（只收到 Bearer token 字符串，返回是否合法：应接受会话 token、`rxh_` API Key 或 `state.auth.user_from_token` 非空）。
  - `static_token` 可传 `std::env::var("REXHUB_MCP_TOKEN").ok().filter(|s|!s.is_empty())`（也可后续 set 到 `state.static_token` RwLock）。
- `guide::SessionVerifier = Arc<dyn Fn(HeaderMap) -> BoxSessionFuture<bool> + Send + Sync>`（注意是完整 `HeaderMap`！内部自行用 `state.auth.token_from_headers(&headers)` 再 `user_from_token` 鉴权，兼容 Cookie/Bearer）；`BoxSessionFuture<'static>` 非泛型生命周期参数（类型别名 `BoxSessionFuture<T>` 只取 T）。
- 总装一行：`rexhub_mcp::guide::mcp_router(mcp_state, session_verifier) -> axum::Router`（已包含 `/api/mcp/guide` 和 `/api/mcp` 与 `/api/mcp/`）。`transport_router(state)` 单独返回 MCP 传输路由。

### `McpServiceBackend::invoke` 的精确 op 全集（源码实测共 22 个，另 `sehuatang_boards` 本地纯函数无需后端）

`bitmagnet_get`, `bitmagnet_search`, `browse_resources`, `cloudsaver_search`, `fetch_browse`, `fetch_entity`, `fetch_latest`, `fetch_list_detail`, `fetch_maker_movies`, `fetch_media_list`, `fetch_rank`, `fetch_tags`, `resource_by_hash`, `run_av_actor_works`, `run_av_movie`, `run_av_search`, `run_media_detail`, `run_media_person_works`, `run_media_search`, `run_scope_search`, `run_web_search`, `search_resources`

各 op 对应业务来源（在 `rexhub-server` 适配器中实现；参数键见上面表格与 `tools.rs`）：
- `run_scope_search`：search crate 聚合函数（返回裸聚合 dict）
- `search_resources` / `resource_by_hash` / `browse_resources`：search crate 的 PG 资源服务（`resource_by_hash` 找不到返回 `Ok(json!(null))`）
- `bitmagnet_search` / `bitmagnet_get`：search crate 的 Bitmagnet 客户端函数
- `cloudsaver_search`：search crate 的 CloudSaver 客户端搜索函数
- `fetch_browse` / `fetch_tags` / `fetch_maker_movies` / `fetch_rank` / `fetch_latest` / `fetch_entity` / `fetch_list_detail`：media crate 的 makers 服务 `fetch_*`（返回未裁减的原始 dict，胶水层负责转 `_av_rows` 等摘要格式）
- `fetch_media_list`：media crate 的 MoviePilot `_fetch_list` 等价函数（返回数组 Value；args 为 `{path, params:{k:v}}`）
- `run_media_search` / `run_media_detail` / `run_media_person_works` / `run_av_search` / `run_av_movie` / `run_av_actor_works` / `run_web_search`：`rexhub-media::mcp_tools` 导出的 7 个 `run_*` 只读 async 函数（args 就是传给它们的单个 dict 参数），server 适配器直接调用。

---

## 4. `rexhub-text`（纯函数 crate；已落地模块签名照源码核对，剩余 5 模块为冻结签名）

所有函数纯内存计算、零 IO（分类 JSON 映射表与番号前缀表已 `include_str!` 内嵌），`&self` 无全局可变状态（jieba 内部懒加载静态实例）。

### 4.1 已落地可用模块（精确签名已核对源码）

- 根模块：`pub mod av, classify, forum_title, region`（`pyutil` 是 crate 私有 `mod pyutil`，外部不可见）。
- `classify`：
  - `pub struct MakerKindOption`（字段自行读源码）
  - `maker_kind_options() -> Vec<MakerKindOption>`
  - `classify_maker_kind(text: &str, urls: &[String], kind_hint: Option<&str>, region_hint: Option<&str>, board_fid: Option<&str>) -> Option<String>`
  - `classify_maker_kind_with_board_map(text: &str, urls: &[String], kind_hint: Option<&str>, region_hint: Option<&str>, board_fid: Option<&str>, board_region_by_key: Option<&std::collections::HashMap<String, String>>) -> Option<String>`（search 查库时注入 `forum.sehuatang` 设置的 `regionByKey` 用此版本）
- `region`（均已核对）：`region_order() -> &'static [String]`、`region_label(&str) -> Option<&'static str>`、`resolve_fs_region(Option<&str>) -> Option<String>`、`indexes_forum_actors(Option<&str>) -> bool`、`coarse_forum_region(Option<&str>) -> Option<&'static str>`、`norm_board_key(Option<&str>) -> String`、`resolve_forum_region(Option<&str>, Option<&HashMap<String,String>>) -> String`、`resolve_forum_region_from_value(...)`（参数读源码）、`forum_region_allows_search(...)`、`known_forum_leaf_keys(Option<&HashMap<String,String>>) -> BTreeSet<String>`、`forum_exclude_specs_for_search(...)`、`forum_allow_specs_for_search(...)`（后 3 个用前先看源码行 194-270）。
- `av`（`av` 根 re-export 同名）：
  - `extract_maker_codes(text: &str, prefix: &str) -> Vec<String>`
  - `parse_maker_code(keyword: &str) -> Option<ParsedMakerCode>`、`normalize_maker_code(&str) -> String`、`maker_code_parts(&str) -> Vec<String>`、`is_av_code_keyword(&str) -> bool`、`is_uncensored_maker_code(&str) -> bool`（`ParsedMakerCode` 字段读 `av/parse.rs` 行 16 起）
  - `std_code_key(code: &str, pad: i32) -> String`、`std_code_key_default(code: &str) -> String`、`code_sort_key(code: &str) -> (u64, u64, String)`
  - `canonical_prefix(&str) -> String`、`prefix_aliases(&str) -> BTreeSet<String>`、`prefixes_equivalent(&a, &b) -> bool`、`is_western_studio_prefix(&str) -> bool`、`western_studio_prefixes() -> &'static HashSet<String>`、`prefix_canonical_map() -> &'static HashMap<String,String>`、`prefix_shape_map() -> &'static HashMap<String,String>`、`resolve_maker_shape(&str) -> &'static str`
  - `escape_ilike(&str) -> String`、`build_av_code_ilike_patterns(&str) -> Vec<String>`、`build_av_code_boundary_re(&str) -> AvCodeBoundaryRe`（`.is_match(&str)`）、`build_av_code_continuation_reject(&str) -> Option<String>`
- `forum_title`（根 re-export）：`clean_forum_zh_title(raw: &str, code: &str, actors: Option<&[String]>, allow_weak: bool) -> String`、`is_fake_forum_title(&str, &str) -> bool`、`is_fake_forum_title_fast(&str, &str) -> bool`、`is_indexable_forum_title(title: &str, code: &str, assume_not_fake: bool) -> bool`、`strip_ai_resolution_noise(&str) -> String` 等（其余见 `forum_title/mod.rs`）。

### 4.2 剩余 5 模块（已落地并全量测试通过；以下为与源码逐字核对的精确签名，search/media/pan 直接按此调用）

`lib.rs` 已导出 `pub mod keywords, pack_bleed, stream, pan_targets, resource_format`（连同原有 `av, classify, forum_title, region`；`pyutil` 仍为 crate 私有）。以下 `Value` 均指 `serde_json::Value`。

1. `pub mod keywords`（`keywords.rs`，Python 真源 `search/keywords.py` + `search/jieba_cut.py`）：
   - `pub fn cut_words(text: &str) -> Vec<(String, bool)>`
   - `pub fn jieba_cut(text: &str) -> Vec<Value>`（基于 `jieba-rs` `.tag()`，返回 `[{"keyword": ..., "required": ...}]`）
   - `pub fn split_alias_query_terms(q: &str, limit: usize) -> Vec<String>`（Python 默认 `limit=2`）
   - `pub fn split_chinese_bigrams(text: &str) -> Vec<Value>`
   - `pub fn extract_keywords(q: &str, mode: &str) -> Vec<Value>`（`mode` 传 `"exact"` / `"fuzzy"` / `"smart"`；Python 默认 `"exact"`）
   - `pub fn has_cjk(text: &str) -> bool`、`pub fn trgm_usable(keyword: &str) -> bool`
   - `pub fn build_keyword_filter(keywords: &[Value], match_mode: &str, full_keyword: Option<&str>, field: &str) -> (String, Vec<Value>, Vec<String>)`
     - 返回 `(sql, params_json, code_bound_keywords)`；`field` 支持 `"both" | "filename" | "title" | "search"`（与 `MatchField` Literal 完全一致）。
     - **SQL 占位符**：严格照 Python 输出 `%s`（片段内含 `ESCAPE '\'`）。search 用 sqlx 时把 `%s` 按出现顺序替换为 `$1..$n` 或走 `QueryBuilder`；`params_json` 每项都是 JSON string（`Value::String`，对应 Python ILIKE pattern 字符串），长度与 SQL 中 `%s` 数量严格相等。
     - `build_av_code_ilike_patterns` 展开的数字补零变体顺序在 Rust 内为确定性排序（Python 用 `set` 顺序随 `PYTHONHASHSEED` 变化），`sql` 中各 OR 分支与 `params_json` 顺序内部一一对应，不影响等价语义。
   - `pub fn name_rank(name: &str, keyword: &str) -> i64`（0–6 档，与 `_name_rank_case` 同口径）。

2. `pub mod resource_format`（`resource_format.rs`，纯内存辅助函数，不含 Bitmagnet/行格式化 IO）：
   - `pub fn to_epoch_seconds(v: &Value) -> i64`
   - `pub fn link_kind_of(link: &str) -> String`（`magnet` / `ed2k` / `share115` / `unavailable` / `other`）
   - `pub fn parse_ed2k(link: &str) -> Option<Value>`（返回 `{"filename":..., "size":..., "hash":...}`，无 `"link"` 键，对齐 `resource_format.py`）
   - `pub fn pack_unsplit_hashes(rows: &[Value]) -> std::collections::HashSet<String>`（纯函数版：把 `rows` 自身出现的 `hash` 视作库内已有资源行）
   - `pub fn pack_unsplit_hashes_with_known(rows: &[Value], known_hashes: &HashSet<String>) -> HashSet<String>`（**search 精确复刻 Python 请用此函数**：search 先自行执行 PG `SELECT hash FROM ... WHERE hash = ANY(...)` 得到 `found` 集合传入，判定与 Python 100% 一致）
   - `pub fn pack_row_unsplit(row: &Value) -> bool`
   - `format_resource` / `format_resources`（含磁力 enrich 与按 source_url 合并）由 `rexhub-search` 内部用以上辅助函数与 `pack_bleed` 组装。

3. `pub mod pack_bleed`（`pack_bleed.rs`，`app/search/pack_bleed.py` 全部公开纯函数）：
   - 常量 `pub const MAX_PREVIEW_IMAGES: usize = 5;`。
   - **参数约定**：Python 中类型为 `Any`（可能是 `list`/`tuple`/非 list/None）的 `ed2k_links` / `images` / `preview_images` 参数统一收 `Option<&Value>`（数组传 `Some(&json!(links))` 或从 row 取 `row.get("ed2k_links")`），保留 Python `isinstance(x, (list, tuple))` 与非空列表判断语义；`fallback_link` 等为 `Option<&str>`；位置顺序与 Python 函数签名一致（Python 的 keyword-only 参数在 Rust 中平铺为位置参数）。
   - 磁力 / ed2k / 链接（`parse_ed2k_link` 返回 `{"filename","size","hash","link"}`；`parse_magnet_link` 返回 `{"hash","link"}` 及可选 `"filename"`/`"size"`）：
     - `pub fn format_size_gb(size: f64) -> String`
     - `pub fn is_public_download_link(link: Option<&str>) -> bool`
     - `pub fn parse_ed2k_link(link: &str) -> Option<Value>`
     - `pub fn parse_magnet_link(link: &str) -> Option<Value>`
     - `pub fn normalize_ed2k_links(ed2k_links: Option<&Value>, fallback_link: Option<&str>) -> Vec<String>`
     - `pub fn link_matches_hash(link: Option<&str>, hash: Option<&str>) -> bool`
     - `pub fn distinct_download_hash_count(ed2k_links: Option<&Value>, fallback_link: Option<&str>) -> usize`
     - `pub fn is_unsplit_multi_hash_row(hash_: Option<&str>, filename: Option<&str>, title: Option<&str>, ed2k_links: Option<&Value>, fallback_link: Option<&str>) -> bool`
     - `pub fn links_for_resource_hash(hash_: Option<&str>, ed2k_links: Option<&Value>, fallback_link: Option<&str>, filename: Option<&str>, title: Option<&str>, unsplit: Option<bool>) -> Vec<String>`
   - 标题 / 描述 / 打包串号 / 抽码：
     - `pub fn get_description_field(description: Option<&str>, label: &str) -> Option<String>`
     - `pub fn first_maker_code_in(text: &str) -> Option<String>`
     - `pub fn resource_names_align(a: &str, b: &str) -> bool`
     - `pub fn is_pack_style_title(title: &str) -> bool`
     - `pub fn is_pack_bleed_item(title: Option<&str>, name: Option<&str>, description: Option<&str>, hash_: Option<&str>, ed2k_link: Option<&str>, ed2k_links: Option<&Value>) -> bool`（第 4 参 `hash_` 对齐 Python 形参位置，函数体内与 Python 一样未使用）
     - `pub fn own_maker_codes_for_index_row(prefix: &str, filename: Option<&str>, title: Option<&str>, film: Option<&str>, resource: Option<&str>, description: Option<&str>, hash_: Option<&str>, ed2k_links: Option<&Value>, ed2k_link: Option<&str>) -> (Vec<String>, bool)`（返回 `(codes, is_pack)`）
   - 预览图与封面：
     - `pub fn image_url_matches_maker_code(url: &str, code: &str) -> bool`
     - `pub fn guess_netcdn_jacket_urls(code: &str) -> Vec<String>`
     - `pub fn is_valid_preview_url(src: &str) -> bool`
     - `pub fn is_jacket_cover_url(url: &str) -> bool`
     - `pub fn is_forum_cover_host(url: &str) -> bool`
     - `pub fn is_unreliable_cover_host(url: &str) -> bool`
     - `pub fn filter_preview_images_in_order(images: Option<&Value>, limit: usize) -> Vec<String>`（注意参数是 `(images, limit)` 而非 `(images, code)`，Python 默认 `limit=MAX_PREVIEW_IMAGES=5`）
     - `pub fn gallery_preview_images(images: Option<&Value>) -> Vec<String>`
     - `pub fn pick_covers_for_code(code: &str, images: Option<&Value>, limit: usize) -> Vec<String>`（Python 默认 `limit=4`）
     - `pub fn pick_previews_for_resource(hash_: &str, name: Option<&str>, ed2k_links: Option<&Value>, fallback_link: Option<&str>, preview_images: Option<&Value>, title: Option<&str>) -> Vec<String>`（Python `hash_` 为必传 `str`）

4. `pub mod pan_targets`（`pan_targets.rs`，`app/rexhub/pan_targets.py`）：
   - `pub fn normalize_source(source: Option<&str>, region: Option<&str>) -> String`
   - `pub fn p115_targets(raw: Option<&Value>) -> Value`（返回 7 键对象 `search/paste/boards/movie/tv/maker/media`，值为 `{"folderCid":..., "folderName":...}`）
   - `pub fn p115_maker_targets(raw: Option<&Value>) -> Value`（返回六区英文 id 6 键对象）
   - `pub fn resolve_p115_folder(raw: Option<&Value>, source: Option<&str>, region: Option<&str>, maker_kind: Option<&str>, folder_cid: Option<&str>) -> (String, String)`（返回 `(folderCid, folderName)`；`folder_cid` 位置在最后第 5 个参数，对应 Python keyword-only 参数 `folder_cid`；若上游拿到数值型 cid 请自行 `to_string()` 后传入）。

5. `pub mod stream`（`stream.rs`，`shortdrama.py` token + `drama_hub.py` HLS 辅助；零 IO，密钥文件读取由 `rexhub-media` 负责）：
   - 常量 `pub const STREAM_TOKEN_TTL: i64 = 21600;`（`6 * 3600`）。
   - 签发与校验（`exp = int(now_ts) + 21600`，严格 `exp < int(now_ts)` 判过期，`exp == int(now_ts)` 有效；HMAC 用原始 `exp_text` 拼接）：
     - `pub fn sign_stream_token_with(user_id: &str, key: &[u8], now_ts: f64) -> String`
     - `pub fn verify_stream_token_with(raw: Option<&str>, key: &[u8], now_ts: f64) -> Option<String>`（token 整体先 strip，按 `.` 分 3 段，成功返回非空 `uid`，空 uid 即使签名对也返回 `None`）
   - 清单与地址：
     - `pub fn hls_with_vod_type(first: &[u8], content_length: Option<&str>) -> Option<Vec<u8>>`：返回 `Some(bytes)` 表示插入了 `#EXT-X-PLAYLIST-TYPE:VOD\n`；返回 `None` 表示不处理/不适用，调用方保持原字节（对应 `shortdrama.py`/`drama_hub.py` 的 `normalized if normalized is not None else raw` 用法）。
     - `pub fn validate_sub(hub_base: &str, sub: &str) -> Result<String, u16>`：对应 `_validate_sub(ctx, sub)`；成功返回 `Ok(trim(sub))`，失败返回 `Err(400)`（调用方用 `ApiError::new(status, "非法播放地址")` 包装）。
     - `pub fn sub_url(hub_base: &str, site: &str, episode_id: &str, target: &str, token_query: &str) -> String`：对应 `_sub_url(ctx, episode_id, target, token_query)`；**第 1 参为 `hub_base`（即 `ctx.base`）**，仅当 `target` 以 `hub_base + "/api/"` 开头时才包装，否则原样返回。
     - `pub fn default_sub_url(hub_base: &str, site: &str, episode_id: &str, target: &str, token_query: &str) -> String`：与 `sub_url` 完全同参同义的别名（同样带 `hub_base` 第 1 参）。
     - `pub fn rewrite_playlist<F>(text: &str, base_url: &str, wrap: F) -> String where F: Fn(&str) -> String`：对应 `_rewrite_playlist`；`base_url` 传最终上游清单绝对地址（若调用方有 `sub` 覆盖，先用 `validate_sub` 校验 `sub` 成功后作为 `base_url`，否则用默认 play URL）。典型用法：`rewrite_playlist(text, &target, |abs| default_sub_url(hub_base, site, ep_id, abs, token_query))`。
     - 其它辅助（精确移植 Python `urllib.parse` 行为，不做预百分号编码）：
       - `pub fn py_urljoin(base: &str, url: &str) -> Option<String>`（Python `ValueError` 对应 `None`）
       - `pub fn py_quote_no_safe(s: &str) -> String`（`urllib.parse.quote(s, safe='')`）
       - `pub fn py_quote_plus(s: &str) -> String`（`urllib.parse.quote_plus`）

测试基线（全部断言 0 跳过 0 放宽）：`classify_vectors.json` 844、`forum_title_vectors.json` 768、`pan_targets_vectors.json` 1035+23+22=1080、`shortdrama_stream_vectors.json` 15+24+9=48 全过；另有 Python 3.12 对拍向量 800+（keywords/pack_bleed/resource_format）全过。release `classify_maker_kind` 1 万次约 42ms（对比 Python 4411ms 约 **105x**）。

## 5. `rexhub-media`（已完成：61 条路由，11 测试通过，clippy `--all-targets --offline -- -D warnings` 通过）

实现位置：`crates/rexhub-media/`。精确覆盖 `crate_route_ownership.json` 中 `"rexhub-media"` 的 61 条路由（按前缀：makers 25、moviepilot 10、shortdrama 14、media 5、settings 4、moreplay 2、services 1；测试遍历 ownership 全部 61 项逐条请求校验未登录 401 及 `makers` 特有 `"未登录"` 文案，其余为 `"登录已过期，请重新登录"`）。静态路由（`/settings`、`/sites`、`/test`、`/search`、`/brand/{filename}` 等）均在 `{site}` 等参数路由前注册。

### 构造与路由挂载

- `#[derive(Clone)] pub struct MediaService`（内部 `Arc`，克隆共享缓存、`stream.key` 实例内缓存与连接池；HTTP handler 与公开方法共用同一底层业务函数）。
- `impl MediaService`：
  - `pub fn new(state: rexhub_core::CoreState) -> Self`
  - `pub fn router(state: rexhub_core::CoreState) -> axum::Router`（关联函数，返回已绑定 state 的 `Router<()>`）
- 自由函数：`pub fn router(state: rexhub_core::CoreState) -> axum::Router`（`rexhub_media::router(state)`，同样返回 `Router<()>`，共 61 条路由）。

### 跨 crate 公开方法（统一签名）

以下 14 个方法均为 `pub async fn <name>(&self, args: &serde_json::Value) -> rexhub_core::ApiResult<serde_json::Value>`，返回**未包 `{status,message,data}` envelope 的底层对象/数组**（错误直接返回 `ApiError`）：

原契约 8 个（makers/AVDB）：

1. `fetch_browse`：args 含 `category, group, tag_id, tag_ids, actor_id, year, main_filter, month, duration, maker_id, director_id, list_id, publisher_id, series_id, series_type, sort_by, order_by`（筛选值为字符串，空串 `""` 走默认/不发送语义；`page`（默认 1）/`limit`（默认 24）为整数）→ `{category, group, tagId, page, items, hasMore}`（`items` 为 Python `_movie_rows` 归一化后的数组，与 `makers/service.py::fetch_browse` 一致）。
2. `fetch_tags`：args `{category?}`（`"0"`..`"4"`，默认 `"0"`）→ `{category, categoryLabel, categories, ...}` 原始 dict。
3. `fetch_maker_movies`：args `{name, page?, limit?}`（`page` 默认 1，`limit` 默认 24）→ `{items, hasMore, makerId}`。
4. `fetch_rank`：args `{category?, period?}`（默认 `"0"`、`"daily"`）→ `{items, category, categoryLabel, period, periodLabel, supported}`。
5. `fetch_latest`：args `{category?, page?, limit?, sort_by?, filter_by?}`（默认 `category="0", page=1, limit=24, sort_by="update", filter_by="all"`）→ `{category, categoryLabel, page, sortBy, filterBy, items, hasMore}` 原始 dict。
6. `fetch_entity`：args `{kind, id}`（`kind` 支持 Python `ENTITY_KINDS`：`maker`/`director`/`series`）→ 实体原始 dict。
7. `fetch_list_detail`：args `{id}` → 片单原始 dict。
8. `fetch_media_list`：args `{path, params?}`（`path` 如 `"discover/tmdb_movies"`；`params` 为 `{k: "v"}` 对象）→ 与 Python `moviepilot_http._fetch_list(path, params)` 完全一致的 JSON **数组** `Value`（非 envelope）。

补充 A 6 个（`CROSS_CRATE_SERVICES.md` 末尾「补充 A」）：

9. `mp_media_search`：args `{source, query, page?}`（`query` 支持中文逗号 `，` 多词拆分并发搜索、按 id 去重合并）→ `moviepilot_media_search` 的 `data` 对象。
10. `mp_detail`：args `{source, ident, media_type?}`（`media_type` 默认 `"movie"`，`movie|tv` 有效）→ `moviepilot_detail` 的 `data` 对象。
11. `mp_person_credits`：args `{source, ident, page?}`（`page` 默认 1，内部 clamp 1..=50）→ `moviepilot_person_credits` 的 `data`（Python 实际结构为 `{personId, page, items, hasMore}`；`source != tmdb` 时先按姓名/别名精确匹配 TMDB 影人并拉全分页，匹配不到回退原源对应分页接口）。
12. `fetch_movie_search`：args `{q, page?, limit?, cnsub?, filter_by?, movie_type?, sort_by?}` → makers 影片搜索未包 envelope 原始 dict（注意参数为 `q` 等蛇形/下划线键，与 Python `service.fetch_movie_search` 关键字参数一致）。
13. `fetch_search`：args `{q, search_type?}` → makers 综合搜索未包 envelope 原始 dict。
14. `fetch_movie_detail`：args `{movie_id}` → makers 影片详情聚合未包 envelope 原始 dict。

### 测试注入与本地代理开关说明

- 无 `std::env::set_var`；单元测试使用 `AppPaths::for_test(tempdir)` 与 `127.0.0.1:0` 本地 mock server。makers 上游通过设置项 AVDB `baseUrl` 指向本地 mock；MoviePilot 上游通过 `moviepilot.baseUrl` 指向本地 mock；TMDB 搜索默认 `https://api.themoviedb.org`，可通过设置项 `tmdb.baseUrl`（或 `tmdb.apiBase`）覆盖为本地 mock（自动拼接 `/3/search/person`）；豆瓣 rexxar personage 映射可通过 `douban.rexxarBaseUrl`（或 `douban.baseUrl`）覆盖，debug 构建无自定义地址时不访问外部豆瓣。
- 媒体流/封面代理默认拒绝私网（防 SSRF）；debug 构建若设置环境变量 `REXHUB_TEST_ALLOW_PRIVATE_PROXY=1` 才放行私网，release 构建完全忽略该变量。crate 内流式测试直接调用内部函数 `allow_private = true` 完成 127.0.0.1 上游验证。
- 短剧 `stream.key` 位于 `state.paths.rexhub_data_dir.join("stream.key")`（原始字节 ≥32、权限 0600、`{path}.lock` flock 跨进程互斥、实例内缓存）；brand 目录为 `state.paths.root.join("web/public/brand/drama")`，文件名限制 `^[a-z0-9_-]{1,40}\.png$`。

---

## 6. `rexhub-search`（已完成：28 条 `/api` 路由，33 测试通过，clippy `--all-targets --offline -- -D warnings` 零告警）

> 注：本节按任务规划为 search 专属补充段（`## 5` 已被先行落盘的 `rexhub-media` 占用，故新起 `## 6`，未改动其他段落）。crate 依赖仅 `rexhub-core` 与 `rexhub-text`（内部依赖），公开方法名与签名严格对齐 `CROSS_CRATE_SERVICES.md`。

### 根导出（`lib.rs`）
- `pub struct SearchService`（`#[derive(Clone)]`，内部持有 `CoreState`）
- `pub fn SearchService::new(state: CoreState) -> Self`
- `pub fn router(state: CoreState) -> axum::Router`（即 `Router<()>`，挂载精确 28 条 `"METHOD /path"`，内部 `SearchService::new(state)` 并 `.with_state(svc)`）
- `pub mod routes`：内部路由构造函数 `pub fn routes::build_router(svc: SearchService) -> Router<()>`（一般集成方直接用根 `router(state)` 即可）。

### `SearchService` 公开方法（全部统一签名 `pub async fn xxx(&self, args: &serde_json::Value) -> rexhub_core::ApiResult<serde_json::Value>`）
1. `pub async fn search_resources(&self, args: &Value) -> ApiResult<Value>`：`args` 支持 `keyword, p, ps, sort_type, filter_time, filter_size, match_mode, with_total_count, region`（另可选支持 `count_only, prefer_chinese, prefer_crack, japan_censored, include_optional_boards`）。`keyword` 长度 <2 返回 400 `"关键词至少 2 个字符"`；PG 未启用/无 DSN 返回 503 `"请先在设置中启用并填写资源库 DSN"`；返回与 Python `resource_service.search_resources` 相同的裸 dict（`keywords/resources/total_count/has_more/page/page_size/match_mode`），`resources` 内字段蛇形命名对齐 `resource_format.py`。
2. `pub async fn resource_by_hash(&self, args: &Value) -> ApiResult<Value>`：`args.hash`；**找不到时返回 `Ok(Value::Null)`**（HTTP `GET /api/resources/{hash}` 路由层把 Null 转 404 `"资源不存在"`；找到时返回 `format_resource` 完整对象含 `resources` 数组，`resources` 按 `article_resources.row_index` 分组、`resource_name` 优先空才回退首链接 `filename`）。
3. `pub async fn browse_resources(&self, args: &Value) -> ApiResult<Value>`：`args` 含 `p, ps, keyword, link_kind, board, board_fid, board_parent, with_total_count`（可空字符串键支持 `Value::Null`）。返回 `{resources, total_count, page, page_size, has_more}` 裸 dict。板块名映射走 `sehuatang-forum.json`（优先 `paths.maps_dir/sites/sehuatang-forum.json` 磁盘只读，回退内嵌），`fid` 已知时 SQL 走 `COALESCE(NULLIF(a.section, ''), a.category) = ANY($1)` 板块名索引，排序 `r.published_at DESC NULLS LAST, r.created_at DESC`，按 `DISTINCT ON (r.tid)` 帖子维度聚合。
4. `pub async fn bitmagnet_search(&self, args: &Value) -> ApiResult<Value>`：`args` 含 `keyword, page, sort_type, filter_time, filter_size`；对应 `bitmagnet_client.search` 返回 dict（`items/total/hasMore/costMs/...`）。未配置 Bitmagnet 库时 `ApiError` status=400 detail=`"请先在设置中启用并填写 Bitmagnet 库 DSN"`。
5. `pub async fn bitmagnet_get(&self, args: &Value) -> ApiResult<Value>`：`args.hash`；对应 `bitmagnet_client.get`；无效 hash 400 `"无效 infoHash"`，未找到 404 `"未找到该种子"`，库未配置 502 detail=`"请先在设置中启用并填写 Bitmagnet 库 DSN"`（与 Python `/api/magnet/detail` 分支映射一致）。HTTP `GET /api/magnet/detail` 与 `GET /api/magnet/search` 的状态码差异按 Python `magnet_routes.py` 原规则在各自 handler 中映射。
6. `pub async fn cloudsaver_search(&self, args: &Value) -> ApiResult<Value>`：`args.keyword`；对应 `cloudsaver_client.search(keyword)`（`min_items=0`）；错误按 `cloudsaver_routes.py` 规则映射（含 `"未启用"/"未配置"/"为空"/"账号"` -> 400，否则 502，detail 保留中文原因）。未配置地址时 detail=`"未配置 CloudSaver 地址"`（400）。
7. `pub async fn run_scope_search(&self, args: &Value) -> ApiResult<Value>`：`args` 含 `scope, keyword, page, page_size, sort_type, filter_time, filter_size, source`；返回**裸聚合 dict** `{scope, keyword, page, sourceErrors, items, hasMore}`（不包 envelope，`_published` 在分页后已移除）。内部参数越界（`page` 不在 1..=100、`page_size` 不在 1..=100）或 `keyword.trim()` 为空返回 `ApiError::bad_request`（中文 detail：`"页码超出允许范围（1-100）"`、`"每页条数超出允许范围（1-100）"`、`"关键词不能为空"`）。HTTP `GET /api/search/scope` 先用 `Q` 校验 `page`/`page_size`（越界直接 422 带 `errors` 列表），再返回裸 JSON。

### 路由函数签名形态与鉴权口径
- 所有 handler 均为 `async fn(State<SearchService>, HeaderMap, ...) -> axum::response::Response`（query 用 `RawQuery`+`QueryMap` 手动解析，body 用 `axum::body::Bytes` 手动校验，鉴权在参数/body 校验之前执行）。
- `require_user` / `require_admin`（`app/auth/routes.py` 版）：401 `{"detail":"未登录"}`，普通用户调管理端点 403 `"需要管理员权限"`（用于 browse/resources/prefix/magnet/p2p/search/scope 及 PUT avdb、PUT cloudsaver、POST avdb/test、POST cloudsaver/test、POST p2psearch/test）。
- `require_session`（`app/rexhub/auth_guard.py` 版）：401 `{"detail":"登录已过期，请重新登录"}`（用于 `/api/avdb/health`、`GET /api/settings/avdb`、`/api/cloudsaver/health`、`/api/cloudsaver/search`、`GET /api/settings/cloudsaver`、`/api/search`、`/api/search/services`）。
- `GET /api/search` 与 `GET /api/search/services` 返回裸 `SearchResponse`/`SearchServicesResponse`（无 envelope）；`GET /api/search/scope` 返回裸聚合 dict；其余成功业务响应按 Python `_wrap` 输出 `{data, message, status:200}`（`message` 为 `"ok"`/`"success"`/`"saved"`/`"empty"` 等，逐个与 Python 对齐）。

### 查询缓存 / PG 执行 / 预算与测试相关约定
- PG 池复用 `state.pg.pool(&state.settings, "resource_db"/"bitmagnet_db")` 与 `pool_for_dsn`；搜索缓存（30s TTL，上限 64）key 含 `state.pg.pool_generation("resource_db")`；`pg_trgm`/`cjk_bigrams` 探测缓存也按 `pool_generation` 失效；前缀索引内存缓存（300s TTL，上限 256）key 同样含 `pool_generation`；前缀 scan SQL 全部带 `LIMIT` 上限（20000）与事务内 `set_config('statement_timeout', ..., true)`（20s），并发扫描用 `Semaphore(4)` 限流。`statement_timeout` 查询失败不污染缓存。
- `prefix-range` 缓存 JSON 落在 `state.paths.data_dir.join("prefix/code-ranges.json")`（与 Python `data/prefix/code-ranges.json` 完全同相对位置），种子 `maps/prefixes/code-ranges.json`，经 `state.json`（JsonStore 原子写 + flock）读写；`refresh=1` 仅管理员生效且采用有界 LIMIT（200000）+20s 超时的扫描，不在请求中做无界全表扫描。
- `run_scope_search`：`want = min(5000, page*page_size+1)`，预算 `min(60.0, 25.0 + (page-1)*2.0)` 秒（测试可经 crate 内 `scope::run_scope_search_with_cfg(state, args, &ScopeTestConfig { budget_s, singleflight_timeout_s })` 覆盖预算与单飞等待超时，默认预算与 Python 相同）。10s 结果缓存上限 64 且只在 `sourceErrors` 为空时写入；同 key single-flight 基于 `tokio::sync::watch`（全异步无阻塞锁跨 await）；跟随者等待超时（默认 75s）后自行计算不死锁。`relevance` 按源 round-robin，去重 key `(title.trim().lower(), sizeBytes, 若 sizeBytes==0 则首个 link.url 否则 "")`，`hasMore = len(deduped) > offset + len(page_items) || raw_more`；P2P Search 跳过时间筛选仍应用容量筛选；AVDB 复用 `core::avdb::AvdbClient`（`fetch_torrents`）。
- AVDB 设置 HTTP 直接用 `core::avdb`（`get_config`/`probe`/`health`）；CloudSaver、P2P Search 客户端全部用 `state.http.client(...)`（复用缓存 reqwest::Client，按请求覆盖 timeout）+ `state.settings`（`cloudsaver`/`p2psearch` 键），读写脱敏（`hasPassword`/`hasApiKey` 不明文回显）及空密码/空 apiKey 沿用已存值的合并规则与 Python 一致。

---

## rexhub-media 的 MCP 检索工具接口

> 原 `rexhub-ai` crate 已彻底移除（LLM / 助手 / 对话预设 / embedding / 翻译全部下线）。MCP 23 个只读工具所需的 7 个检索实现已迁移到 `rexhub-media/src/mcp_tools.rs`：
> - `pub async fn run_media_search / run_media_detail / run_media_person_works / run_av_search / run_av_movie / run_av_actor_works / run_web_search (svc: &MediaService, args: &Value) -> ApiResult<Value>`（返回 dict 形状与 Python `app/mcp_api/search_tools.py` 的 `run_*` 完全一致，供 MCP `structuredContent` 直接使用）。
> - `pub fn settings_router()`：挂载 `GET/PUT /api/settings/web-search`（管理员），读写 `web.search` 设置键（读取时兼容旧键 `ai.webSearch`），供 MCP `web_search` 工具使用。
> - `resolve_web_search_config` / `web_search_public` 同模块公开。

---

## rexhub-pan 公开接口

> 已完成：精确 35 条路由（27 条 `/api/pan/*` + 8 条 `/api/settings/p115*`，与 `contract/crate_route_ownership.json` 键 `rexhub-pan` 完全相等）。`cargo test -p rexhub-pan --offline` 14 项测试通过（全程 `AppPaths::for_test` + `127.0.0.1:0` mock 上游），`cargo clippy -p rexhub-pan --all-targets --offline -- -D warnings` 通过，`cargo check -p rexhub-server --offline` 通过。

### 根导出与 `PanService` 构造器（`src/lib.rs`）
- `pub struct PanService`（`#[derive(Clone)]`，内部 `Arc` 共享缓存、P115 client 池、缩略图 LRU 与解压单实例管理器）。
- `pub fn new(state: CoreState) -> Self`（生产 `P115Endpoints::default()`；**不会**自动启动后台 worker）。
- `pub fn with_endpoints(state: CoreState, endpoints: P115Endpoints) -> Self`（注入 mock/自定义 115 上游域名）。
- `pub fn with_options(state: CoreState, endpoints: P115Endpoints, opts: PanOptions) -> Self`（测试可注入短轮询间隔、分享页间隔、上传大小/磁盘余量阈值、解压配额与直链解密测试钩子；`PanOptions: Default + Clone`，默认值对齐 Python）。
- `pub fn router(&self) -> axum::Router`（`Router<()>`，已 `.with_state(self.clone())`；`/api/pan/upload` 关闭 axum 默认 2MB body 限制并自行流式落盘限 20GB）。
- `pub async fn start_background_workers(&self)`：显式启动后台解压监督循环，`AtomicBool` 保证单实例重复调用幂等；队列执行仍由 `POST /api/pan/extract/start` 触发，监督循环只在队列 `running=true` 且执行句柄意外退出时恢复拉起。
- 供 `ai` / MCP 工具调用（签名固定）：
  ```rust
  pub async fn save_to_drive(&self, args: &serde_json::Value) -> rexhub_core::ApiResult<serde_json::Value>
  ```
  - `args`：`{"urls": [...], "password": "...", "cid": "0"}`。
  - 成功返回 Python `pan115.py::save_to_drive` 同构裸 dict：`{"mode": "share"|"cloud"|"mixed", "count", "received", "cloud", "errors"}`（HTTP `POST /api/pan/save` 同样返回裸 JSON，不包 `Envelope`）。
  - 失败返回 `Err(ApiError)`：`detail` 为中文错误文本；包含「尚未绑定」时 status=409，其余上游/转存失败 status=502（对齐 Python `_upstream_error`）。`/api/pan/share` 与 `/api/pan/offline` 返回 Python `_p115_json_response` 包壳（`{data,message,status}`，状态码 200 或 400，`data` 含 `destCid/destName/makerKind` 等）。
