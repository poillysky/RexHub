//! RexHub Telegram 群组下载管理（纯 Rust 重写 telegramdl 核心能力）。

mod db;
mod downloader;
mod index;
mod monitor;
mod organizer;
mod progress;
mod routes;
mod tasks;
mod tg;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use axum::Router;
use axum::routing::{get, patch, post};
use dashmap::{DashMap, DashSet};
use rexhub_core::CoreState;
use sqlx::SqlitePool;
use tokio::sync::OnceCell;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub use organizer::*;
pub use tg::{
    TG_BLACKLIST_KEY, TG_SETTING_KEY, TgConfig, TgManager, load_blacklist, load_config,
    save_blacklist, save_config,
};

pub const DEFAULT_TAG_BLACKLIST: &[&str] = &[
    // hub / promo
    "半糖",
    "推荐",
    "热门",
    "精选",
    "合集",
    "资源",
    // platform / broadcast hubs
    "主播",
    "直播",
    "快手",
    "抖音",
    "色播",
    "推特",
    "易直播",
    "喵播",
    "双人",
    "新人播",
    "黄播",
    "花椒",
    "斗鱼",
    "直播录像",
    "直播间",
    "随缘直播间",
    // geo / content type
    "网红",
    "越南",
    "中国",
    "国产",
    "国产精品",
    "福利",
    "福利姬",
    "录屏",
    "定制",
    "大尺度",
    "偷拍宿舍",
    "高清",
    // recurring nick / persona hubs (pollute 关联)
    "小妲己",
    "小奶猫",
    "小狐狸",
    // body / look / role attrs (not person handles)
    "虎牙",
    "巨乳",
    "极品",
    "番茄",
    "翘臀",
    "啪啪",
    "清纯",
    "少妇",
    "萝莉",
    "学生",
    "学妹",
    "学姐",
    "御姐",
    "人妻",
    "极品人妻",
    "姐姐",
    "小姐姐",
    "高颜值",
    "反差",
    "反差尤物",
    "尤物",
    "白虎",
    "大奶",
    "性感",
    "美女",
    "美人儿",
    "混血",
    "可爱",
    "粉粉嫩嫩",
    "童颜巨乳",
    "一线馒头",
    "一线天",
    "白丝",
    "黑丝",
    "丝袜",
    "黑丝袜",
    "口交",
    "喷水",
    "调教",
    "自拍",
    "高潮",
    "自慰",
    "跳蛋",
    "裸舞",
    "女神",
    "大长腿",
    "潮喷",
    "露脸",
    "屁眼",
    "脱衣舞",
    "玩具",
    "小妹妹",
    "销售客服",
    "肛塞",
    "全裸",
    "骚货",
    "母狗",
    "情趣",
    "双飞",
    "约炮",
    "宿舍",
    "声音超甜",
];

pub struct RunnerHandle {
    pub cancel: CancellationToken,
    pub handle: JoinHandle<()>,
}

pub struct TelegramInner {
    pub state: CoreState,
    pub tg: TgManager,
    pub db: OnceCell<SqlitePool>,
    pub runners: DashMap<i64, RunnerHandle>,
    pub scans: DashMap<String, CancellationToken>,
    pub live: DashMap<i64, serde_json::Value>,
    pub tag_cache: DashMap<String, (std::time::Instant, serde_json::Value)>,
    pub download_root: std::path::PathBuf,
    pub auto_index_started: std::sync::atomic::AtomicBool,
    pub temp_cleanup_started: std::sync::atomic::AtomicBool,
    pub index_chat_ver: DashMap<String, u64>,
    pub index_global_ver: std::sync::atomic::AtomicU64,
    pub active_tasks: std::sync::atomic::AtomicUsize,
    pub slot_notify: tokio::sync::Notify,
    pub temp_cleanup_notify: tokio::sync::Notify,
    pub generations: DashMap<i64, u64>,
    pub active_progress: DashMap<i64, DashMap<i32, serde_json::Value>>,
    pub task_count_cache: DashMap<i64, (std::time::Instant, serde_json::Value)>,
    pub refreshing_counts: DashSet<i64>,
    pub chat_notify: DashMap<String, Arc<tokio::sync::Notify>>,
}

#[derive(Clone)]
pub struct TelegramService {
    pub(crate) inner: Arc<TelegramInner>,
}

impl TelegramService {
    pub fn new(state: CoreState) -> Self {
        let download_root = std::env::var("REXHUB_TG_DOWNLOAD_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| state.paths.data_dir.join("telegram-downloads"));
        let tg = TgManager::new(state.clone());
        Self {
            inner: Arc::new(TelegramInner {
                state,
                tg,
                db: OnceCell::new(),
                runners: DashMap::new(),
                scans: DashMap::new(),
                live: DashMap::new(),
                tag_cache: DashMap::new(),
                download_root,
                auto_index_started: std::sync::atomic::AtomicBool::new(false),
                temp_cleanup_started: std::sync::atomic::AtomicBool::new(false),
                index_chat_ver: DashMap::new(),
                index_global_ver: std::sync::atomic::AtomicU64::new(0),
                active_tasks: std::sync::atomic::AtomicUsize::new(0),
                slot_notify: tokio::sync::Notify::new(),
                temp_cleanup_notify: tokio::sync::Notify::new(),
                generations: DashMap::new(),
                active_progress: DashMap::new(),
                task_count_cache: DashMap::new(),
                refreshing_counts: DashSet::new(),
                chat_notify: DashMap::new(),
            }),
        }
    }

    pub async fn db(&self) -> Result<&SqlitePool, String> {
        self.inner
            .db
            .get_or_try_init(|| async {
                let path = self.inner.state.paths.data_dir.join("telegram.db");
                db::open_db(&path)
                    .await
                    .map_err(|e| format!("打开 Telegram 数据库失败：{e}"))
            })
            .await
    }

    pub fn invalidate_task_counts(&self, task_id: Option<i64>) {
        match task_id {
            Some(id) => {
                self.inner.task_count_cache.remove(&id);
            }
            None => self.inner.task_count_cache.clear(),
        }
    }

    pub fn chat_notify(&self, chat_id: &str) -> Arc<tokio::sync::Notify> {
        self.inner
            .chat_notify
            .entry(chat_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Notify::new()))
            .clone()
    }

    pub fn invalidate_tag_cache(&self, chat_id: Option<&str>) {
        match chat_id {
            Some(cid) => {
                self.inner.tag_cache.remove(cid);
            }
            None => self.inner.tag_cache.clear(),
        }
    }

    pub fn router(&self) -> Router {
        Router::new()
            .route("/api/telegram/status", get(routes::status))
            .route("/api/telegram/account", get(routes::account))
            .route("/api/telegram/send-code", post(routes::send_code))
            .route("/api/telegram/sign-in", post(routes::sign_in))
            .route("/api/telegram/2fa", post(routes::two_fa))
            .route("/api/telegram/logout", post(routes::logout))
            .route(
                "/api/telegram/test-connection",
                post(routes::test_connection),
            )
            .route("/api/telegram/reconnect", post(routes::reconnect))
            .route("/api/telegram/chats", get(routes::chats))
            .route(
                "/api/telegram/tasks",
                get(routes::list_tasks).post(routes::create_task),
            )
            .route(
                "/api/telegram/tasks/batch",
                post(routes::create_tasks_batch),
            )
            .route(
                "/api/telegram/tasks/{task_id}",
                get(routes::get_task).delete(routes::delete_task),
            )
            .route(
                "/api/telegram/tasks/{task_id}/settings",
                patch(routes::update_task),
            )
            .route(
                "/api/telegram/tasks/{task_id}/tags",
                patch(routes::update_task),
            )
            .route(
                "/api/telegram/tasks/{task_id}/start",
                post(routes::start_task),
            )
            .route(
                "/api/telegram/tasks/{task_id}/pause",
                post(routes::pause_task),
            )
            .route(
                "/api/telegram/tasks/{task_id}/clear-log",
                post(routes::clear_log),
            )
            .route(
                "/api/telegram/tasks/{task_id}/reorganize-local",
                post(routes::reorganize_local),
            )
            .route(
                "/api/telegram/tasks/{task_id}/files",
                get(routes::task_files),
            )
            .route(
                "/api/telegram/tasks/{task_id}/queue",
                get(routes::task_queue),
            )
            .route(
                "/api/telegram/tasks/settings/defaults",
                get(routes::settings_defaults),
            )
            .route("/api/telegram/history", get(routes::history))
            .route("/api/telegram/history/groups", get(routes::history_groups))
            .route(
                "/api/telegram/history/{item_id}/file",
                get(routes::history_file),
            )
            .route("/api/telegram/index/{chat_id}", get(routes::index_overview))
            .route(
                "/api/telegram/index/{chat_id}/meta",
                get(routes::index_meta),
            )
            .route(
                "/api/telegram/index/{chat_id}/scan",
                post(routes::index_scan),
            )
            .route(
                "/api/telegram/index/{chat_id}/stop",
                post(routes::index_stop),
            )
            .route(
                "/api/telegram/index/{chat_id}/tags",
                get(routes::index_tags),
            )
            .route(
                "/api/telegram/index/{chat_id}/tags/suggest",
                get(routes::index_tag_suggest),
            )
            .route(
                "/api/telegram/index/{chat_id}/tags/related",
                get(routes::index_tag_related),
            )
            .route(
                "/api/telegram/index/{chat_id}/items",
                get(routes::index_items),
            )
            .route(
                "/api/telegram/index/{chat_id}/tag-links",
                get(routes::index_tag_links)
                    .post(routes::create_tag_link)
                    .delete(routes::delete_tag_link),
            )
            .route(
                "/api/telegram/index/{chat_id}/auto-scan",
                patch(routes::index_auto_scan),
            )
            .route(
                "/api/telegram/settings/common-chats",
                get(routes::get_common_chats).put(routes::put_common_chats),
            )
            .route(
                "/api/telegram/settings/runtime",
                get(routes::get_runtime).put(routes::put_runtime),
            )
            .route(
                "/api/telegram/settings/tag-blacklist",
                get(routes::get_blacklist)
                    .put(routes::put_blacklist)
                    .post(routes::add_blacklist),
            )
            .route(
                "/api/telegram/settings/tag-blacklist/reset",
                post(routes::reset_blacklist),
            )
            .route(
                "/api/telegram/settings/tag-blacklist/{tag}",
                axum::routing::delete(routes::delete_blacklist),
            )
            .with_state(self.clone())
    }

    pub async fn auto_reconnect(&self) {
        self.start_auto_index_loop();
        self.start_temp_cleanup_loop();
        let mut resume_ids: Vec<i64> = Vec::new();
        if let Ok(pool) = self.db().await
            && let Ok(tasks) = db::list_tasks(pool).await
        {
            for t in tasks {
                if t.status == "running" {
                    let _ = db::patch_task(
                        pool,
                        t.id,
                        &db::TaskPatch {
                            status: Some("paused".into()),
                            ..Default::default()
                        },
                    )
                    .await;
                    let _ =
                        db::append_log(pool, t.id, "服务已重启，任务暂停等待 Telegram 连接").await;
                    resume_ids.push(t.id);
                }
            }
        }
        let cfg = load_config(&self.inner.state).await;
        if !cfg.api_configured() {
            return;
        }
        let session_exists = tokio::fs::try_exists(self.inner.tg.session_path())
            .await
            .unwrap_or(false);
        if !session_exists {
            return;
        }
        let res = self.inner.tg.reconnect().await;
        let connected = res.get("ok").and_then(serde_json::Value::as_bool) == Some(true);
        if connected {
            if let Ok(pool) = self.db().await {
                for id in &resume_ids {
                    let _ = db::patch_task(
                        pool,
                        *id,
                        &db::TaskPatch {
                            status: Some("running".into()),
                            ..Default::default()
                        },
                    )
                    .await;
                    let _ = db::append_log(pool, *id, "Telegram 已连接，自动恢复任务").await;
                    let _ = tasks::spawn_task(self, *id);
                }
            }
            self.start_auto_index_loop();
        }
    }

    /// 定时清理临时目录中无法再续录的死文件（启动立即执行一次，之后按配置间隔）。
    pub fn start_temp_cleanup_loop(&self) {
        if self
            .inner
            .temp_cleanup_started
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let svc = self.clone();
        tokio::spawn(async move {
            loop {
                svc.cleanup_dead_temp_once().await;
                let cfg = load_config(&svc.inner.state).await;
                let sec = cfg.temp_cleanup_interval_sec.clamp(300, 86400) as u64;
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(sec)) => {}
                    // 保存运行设置后立即按新间隔重新计时
                    _ = svc.inner.temp_cleanup_notify.notified() => {}
                }
            }
        });
    }

    pub async fn cleanup_dead_temp_once(&self) {
        // 读取任务列表失败时宁可跳过，避免把可续录文件误判为孤儿
        let Ok(pool) = self.db().await else {
            return;
        };
        let Ok(tasks) = db::list_tasks(pool).await else {
            return;
        };
        let mut known = std::collections::HashSet::new();
        let mut running = std::collections::HashSet::new();
        for t in tasks {
            let group = organizer::sanitize_name(&t.chat_title, 120);
            if t.status == "running" {
                running.insert(group.clone());
            }
            known.insert(group);
        }
        let root = self.inner.download_root.clone();
        let _ = tokio::task::spawn_blocking(move || {
            progress::cleanup_dead_temp_dirs(&root, &known, &running);
        })
        .await;
    }

    pub fn start_auto_index_loop(&self) {
        if self
            .inner
            .auto_index_started
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let svc = self.clone();
        tokio::spawn(async move {
            index::auto_scan_loop(svc).await;
        });
    }
}
