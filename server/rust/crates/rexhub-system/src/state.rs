use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bytes::Bytes;
use dashmap::DashMap;
use serde_json::Value;

use rexhub_core::CoreState;

pub struct MediaCache {
    pub map: HashMap<String, (Bytes, String)>,
    pub order: VecDeque<String>,
    pub total_bytes: usize,
}

pub struct TimedCache<T> {
    pub map: HashMap<String, (Instant, T)>,
    pub order: VecDeque<String>,
}

impl<T> Default for TimedCache<T> {
    fn default() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<T: Clone> TimedCache<T> {
    pub fn get(&mut self, key: &str, ttl_secs: u64, now: Instant) -> Option<T> {
        let hit = self.map.get(key).and_then(|(at, v)| {
            if now.duration_since(*at).as_secs() < ttl_secs {
                Some(v.clone())
            } else {
                None
            }
        });
        if hit.is_none() {
            self.map.remove(key);
        }
        hit
    }

    pub fn put(&mut self, key: String, value: T, max_entries: usize, now: Instant) {
        if !self.map.contains_key(&key) {
            self.order.push_back(key.clone());
        }
        self.map.insert(key, (now, value));
        while self.map.len() > max_entries {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

pub struct IconCaches {
    pub media: Mutex<MediaCache>,
    pub json_docs: Mutex<TimedCache<Value>>,
    pub repo_descs: Mutex<TimedCache<String>>,
}

impl Default for IconCaches {
    fn default() -> Self {
        Self {
            media: Mutex::new(MediaCache {
                map: HashMap::new(),
                order: VecDeque::new(),
                total_bytes: 0,
            }),
            json_docs: Mutex::new(TimedCache::default()),
            repo_descs: Mutex::new(TimedCache::default()),
        }
    }
}

pub struct ProbeCacheEntry {
    pub at: f64,
    pub online: bool,
    pub latency: Option<i64>,
}

pub struct SystemState {
    pub core: CoreState,
    pub progress: Arc<DashMap<String, Value>>,
    pub backup_op_lock: Arc<tokio::sync::Mutex<()>>,
    pub icon_caches: Arc<IconCaches>,
    pub probe_cache: Mutex<HashMap<String, ProbeCacheEntry>>,
}

impl SystemState {
    pub fn new(core: CoreState) -> Arc<Self> {
        Arc::new(Self {
            core,
            progress: Arc::new(DashMap::new()),
            backup_op_lock: Arc::new(tokio::sync::Mutex::new(())),
            icon_caches: Arc::new(IconCaches::default()),
            probe_cache: Mutex::new(HashMap::new()),
        })
    }
}
