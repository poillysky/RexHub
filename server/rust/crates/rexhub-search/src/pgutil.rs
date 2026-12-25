use std::time::Duration;

use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::Value;
use sqlx::postgres::{PgArguments, PgRow};
use sqlx::{PgPool, Postgres, Row};

use rexhub_core::CoreState;

pub const RESOURCE_DB_UNAVAILABLE: &str = "请先在设置中启用并填写资源库 DSN";
pub const BITMAGNET_DB_UNAVAILABLE: &str = "请先在设置中启用并填写 Bitmagnet 库 DSN";

#[derive(Debug, Clone)]
pub enum PgParam {
    Text(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    TextArray(Vec<String>),
    BytesArray(Vec<Vec<u8>>),
    NullText,
}

impl PgParam {
    pub fn from_json(v: &Value) -> Self {
        match v {
            Value::String(s) => PgParam::Text(s.clone()),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    PgParam::Int(i)
                } else {
                    PgParam::Float(n.as_f64().unwrap_or(0.0))
                }
            }
            Value::Bool(b) => PgParam::Bool(*b),
            _ => PgParam::NullText,
        }
    }
}

/// Renumber `$1..$k` (by first appearance in SQL text, deduping repeated refs) or `%s`
/// placeholders into sequential `$start+1 ..` placeholders. Returns `(sql, ordered_params)`.
pub fn renumber_fragment(
    frag: &str,
    frag_params: &[PgParam],
    start: usize,
) -> (String, Vec<PgParam>) {
    if frag_params.is_empty() {
        return (frag.to_string(), Vec::new());
    }
    if frag.contains("%s") {
        let mut out = String::with_capacity(frag.len() + 16);
        let mut rest = frag;
        let mut idx = 0;
        let mut ordered = Vec::new();
        while let Some(pos) = rest.find("%s") {
            out.push_str(&rest[..pos]);
            if idx < frag_params.len() {
                out.push_str(&format!("${}", start + ordered.len() + 1));
                ordered.push(frag_params[idx].clone());
            } else {
                out.push_str("%s");
            }
            rest = &rest[pos + 2..];
            idx += 1;
        }
        out.push_str(rest);
        return (out, ordered);
    }

    let mut local_to_global: Vec<Option<usize>> = vec![None; frag_params.len()];
    let mut ordered: Vec<PgParam> = Vec::new();
    let mut out = String::with_capacity(frag.len() + 16);
    let bytes = frag.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            let start_b = i + 1;
            let mut end = start_b;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            let n: usize = frag[start_b..end].parse().unwrap_or(0);
            if n >= 1 && n <= frag_params.len() {
                let slot = &mut local_to_global[n - 1];
                let g = match slot {
                    Some(g) => *g,
                    None => {
                        let g = start + ordered.len() + 1;
                        ordered.push(frag_params[n - 1].clone());
                        *slot = Some(g);
                        g
                    }
                };
                out.push_str(&format!("${g}"));
            } else {
                out.push_str(&frag[i..end]);
            }
            i = end;
        } else {
            let ch = frag[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    (out, ordered)
}

#[derive(Debug, Default, Clone)]
pub struct SqlBuilder {
    pub sql: String,
    pub params: Vec<PgParam>,
}

impl SqlBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_bind(&mut self, p: PgParam) -> String {
        self.params.push(p);
        format!("${}", self.params.len())
    }

    pub fn push_fragment(&mut self, frag: &str, frag_params: Vec<PgParam>) {
        let start = self.params.len();
        let (sql, ordered) = renumber_fragment(frag, &frag_params, start);
        self.sql.push_str(&sql);
        self.params.extend(ordered);
    }
}

pub fn bind_params<'q>(
    mut q: sqlx::query::Query<'q, Postgres, PgArguments>,
    params: &'q [PgParam],
) -> sqlx::query::Query<'q, Postgres, PgArguments> {
    for p in params {
        q = match p {
            PgParam::Text(s) => q.bind(s.as_str()),
            PgParam::Int(n) => q.bind(*n),
            PgParam::Float(f) => q.bind(*f),
            PgParam::Bool(b) => q.bind(*b),
            PgParam::TextArray(arr) => q.bind(arr.clone()),
            PgParam::BytesArray(arr) => q.bind(arr.clone()),
            PgParam::NullText => q.bind(Option::<String>::None),
        };
    }
    q
}

/// Execute a PG query with transaction-local statement_timeout / planner settings.
/// Returns `Err(String)` preserving PostgreSQL's original message (e.g.
/// "canceling statement due to statement timeout") for Python-compatible checks.
pub async fn pg_query_rows(
    pool: &PgPool,
    sql: &str,
    params: &[PgParam],
    timeout_ms: Option<u64>,
    force_ordered: bool,
) -> Result<Vec<PgRow>, String> {
    let outer_budget_ms = timeout_ms.map(|ms| ms + 15_000).unwrap_or(90_000);
    let fut = async {
        let mut tx = pool.begin().await.map_err(|e| sqlx_err_msg(&e))?;
        if let Some(ms) = timeout_ms
            && ms > 0
        {
            sqlx::query("SELECT set_config('statement_timeout', $1, true)")
                .bind(ms.to_string())
                .execute(&mut *tx)
                .await
                .map_err(|e| sqlx_err_msg(&e))?;
        }
        if force_ordered {
            sqlx::query("SELECT set_config('enable_seqscan', 'off', true)")
                .execute(&mut *tx)
                .await
                .map_err(|e| sqlx_err_msg(&e))?;
            sqlx::query("SELECT set_config('enable_bitmapscan', 'off', true)")
                .execute(&mut *tx)
                .await
                .map_err(|e| sqlx_err_msg(&e))?;
        }
        let rows = bind_params(sqlx::query(sql), params)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| sqlx_err_msg(&e))?;
        tx.commit().await.map_err(|e| sqlx_err_msg(&e))?;
        Ok(rows)
    };
    match tokio::time::timeout(Duration::from_millis(outer_budget_ms), fut).await {
        Ok(r) => r,
        Err(_) => Err("canceling statement due to statement timeout".to_string()),
    }
}

pub fn is_timeout_msg(msg: &str) -> bool {
    let low = msg.to_lowercase();
    low.contains("timeout")
        || low.contains("statement timeout")
        || low.contains("canceling statement")
}

pub async fn bm_is_configured(state: &CoreState) -> bool {
    let raw = state.settings.get_dict("bitmagnet_db").await;
    raw.get("enabled")
        .map(rexhub_core::serde_util::parse_python_bool)
        .unwrap_or(false)
        && raw
            .get("dsn")
            .and_then(Value::as_str)
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
}

pub fn row_val_i64(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s
            .trim()
            .parse::<i64>()
            .or_else(|_| s.trim().parse::<f64>().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::Bool(true)) => 1,
        Some(Value::Bool(false)) => 0,
        _ => 0,
    }
}

pub fn row_i64(row: &PgRow, key: &str) -> i64 {
    row_opt_i64(row, key).unwrap_or(0)
}

pub fn row_opt_i64(row: &PgRow, key: &str) -> Option<i64> {
    if let Ok(Some(v)) = row.try_get::<Option<i64>, _>(key) {
        return Some(v);
    }
    if let Ok(Some(v)) = row.try_get::<Option<i32>, _>(key) {
        return Some(i64::from(v));
    }
    if let Ok(Some(v)) = row.try_get::<Option<i16>, _>(key) {
        return Some(i64::from(v));
    }
    if let Ok(Some(v)) = row.try_get::<Option<String>, _>(key) {
        return v.trim().parse::<i64>().ok();
    }
    if let Ok(Some(v)) = row.try_get::<Option<f64>, _>(key) {
        return Some(v as i64);
    }
    None
}

pub fn row_str(row: &PgRow, key: &str) -> String {
    row.try_get::<Option<String>, _>(key)
        .ok()
        .flatten()
        .unwrap_or_default()
}

pub fn row_str_vec(row: &PgRow, key: &str) -> Vec<String> {
    row.try_get::<Option<Vec<String>>, _>(key)
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Extract PostgreSQL native message for sqlx errors (matching psycopg `str(exc)`),
/// avoiding sqlx's English wrapper `"error returned from database: ..."`.
pub fn sqlx_err_msg(e: &sqlx::Error) -> String {
    if let sqlx::Error::Database(db) = e {
        return db.message().to_string();
    }
    e.to_string()
}

pub fn row_ts_iso(row: &PgRow, key: &str) -> Value {
    if let Ok(Some(d)) = row.try_get::<Option<chrono::NaiveDate>, _>(key) {
        return Value::String(d.format("%Y-%m-%d").to_string());
    }
    if let Ok(Some(dt)) = row.try_get::<Option<DateTime<Utc>>, _>(key) {
        return Value::String(dt.format("%Y-%m-%dT%H:%M:%S").to_string());
    }
    if let Ok(Some(dt)) = row.try_get::<Option<NaiveDateTime>, _>(key) {
        return Value::String(dt.format("%Y-%m-%dT%H:%M:%S").to_string());
    }
    if let Ok(Some(s)) = row.try_get::<Option<String>, _>(key) {
        return Value::String(s);
    }
    Value::Null
}

pub fn row_unix(row: &PgRow, key: &str) -> i64 {
    if let Ok(Some(dt)) = row.try_get::<Option<DateTime<Utc>>, _>(key) {
        return dt.timestamp();
    }
    if let Ok(Some(dt)) = row.try_get::<Option<NaiveDateTime>, _>(key) {
        return dt.and_utc().timestamp();
    }
    if let Ok(Some(n)) = row.try_get::<Option<i64>, _>(key) {
        return if n > 1_000_000_000_000 { n / 1000 } else { n };
    }
    if let Ok(Some(s)) = row.try_get::<Option<String>, _>(key) {
        return to_epoch_seconds(&Value::String(s));
    }
    0
}

pub fn to_epoch_seconds(v: &Value) -> i64 {
    match v {
        Value::Null => 0,
        Value::Number(n) => {
            let n = n.as_f64().unwrap_or(0.0);
            if n > 1_000_000_000_000.0 {
                (n / 1000.0) as i64
            } else {
                n as i64
            }
        }
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                return 0;
            }
            if let Ok(dt) = DateTime::parse_from_rfc3339(t) {
                return dt.timestamp();
            }
            if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S") {
                return dt.and_utc().timestamp();
            }
            if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S") {
                return dt.and_utc().timestamp();
            }
            0
        }
        _ => 0,
    }
}

pub fn ts_millis(v: &Value) -> f64 {
    if let Some(n) = v.as_f64() {
        return n * 1000.0;
    }
    if let Some(s) = v.as_str() {
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return dt.timestamp_millis() as f64;
        }
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S") {
            return dt.and_utc().timestamp_millis() as f64;
        }
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
            return dt.and_utc().timestamp_millis() as f64;
        }
    }
    0.0
}
