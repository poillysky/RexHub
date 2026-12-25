use std::collections::HashMap;
use std::sync::LazyLock;

use serde_json::Value;

const REGIONS_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../maps/regions/regions.json"
));

static REGION_ALIASES: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    let mut out = HashMap::new();
    if let Ok(v) = serde_json::from_str::<Value>(REGIONS_JSON)
        && let Some(obj) = v.get("aliases").and_then(Value::as_object)
    {
        for (k, val) in obj {
            if let Some(s) = val.as_str() {
                out.insert(k.to_lowercase(), s.to_string());
            }
        }
    }
    out
});

pub fn normalize_search_region(raw: Option<&str>) -> Option<String> {
    let key = raw.unwrap_or("").trim().to_lowercase();
    if key.is_empty() {
        return None;
    }
    REGION_ALIASES.get(&key).cloned()
}

pub async fn forum_region_by_key(state: &rexhub_core::CoreState) -> HashMap<String, String> {
    let raw = state.settings.get_dict("forum.sehuatang").await;
    let src = raw
        .get("regionByKey")
        .or_else(|| raw.get("region_by_key"))
        .and_then(Value::as_object);
    let mut out = HashMap::new();
    if let Some(obj) = src {
        for (k, v) in obj {
            let key = rexhub_text::region::norm_board_key(Some(k));
            let val = v.as_str().unwrap_or("").trim().to_lowercase();
            if !key.is_empty()
                && matches!(
                    val.as_str(),
                    "japan" | "china" | "western" | "mixed" | "other"
                )
            {
                out.insert(key, val);
            }
        }
    }
    out
}

pub fn board_fid_allowed(
    board_fid: Option<&str>,
    region: Option<&str>,
    region_map: Option<&HashMap<String, String>>,
) -> bool {
    let Some(key) = normalize_search_region(region) else {
        return true;
    };
    let fid = board_fid.unwrap_or("").trim();
    if fid.is_empty() {
        return false;
    }
    rexhub_text::region::forum_region_allows_search(Some(fid), Some(&key), region_map)
}

fn parse_spec(spec: &str) -> (String, bool) {
    let s = spec.trim();
    if s.is_empty() {
        return (String::new(), false);
    }
    let tree = s.ends_with('*');
    let fid = if tree { &s[..s.len() - 1] } else { s };
    // Python _fid_sql always matches fid or fid:% regardless of tree flag.
    (
        fid.to_string(),
        tree || (!fid.contains(':') && fid.chars().all(|c| c.is_ascii_digit())),
    )
}

fn safe_fid_sql(fid: &str) -> String {
    if fid.is_empty() {
        return "FALSE".to_string();
    }
    // Only allow characters produced by board key specs (digits, ':', alnum, '-').
    if !fid
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_'))
    {
        return "FALSE".to_string();
    }
    format!("(rs.board_fid = '{fid}' OR rs.board_fid LIKE '{fid}:%')")
}

fn spec_sql(spec: &str) -> String {
    let (fid, _) = parse_spec(spec);
    if fid.is_empty() {
        "FALSE".to_string()
    } else {
        safe_fid_sql(&fid)
    }
}

fn specs_or_sql(specs: &[String]) -> String {
    let parts: Vec<String> = specs
        .iter()
        .filter(|s| !parse_spec(s).0.is_empty())
        .map(|s| spec_sql(s))
        .collect();
    if parts.is_empty() {
        return "FALSE".to_string();
    }
    format!("({})", parts.join(" OR "))
}

/// Port of `region_board_allowlist.region_allowlist_sql` returning `AND (...)` fragment.
pub fn region_allowlist_sql(region: &str, region_map: &HashMap<String, String>) -> String {
    let Some(key) = normalize_search_region(Some(region)) else {
        return String::new();
    };
    let allow = rexhub_text::region::forum_allow_specs_for_search(Some(&key), Some(region_map));
    if allow.is_empty() {
        return "AND FALSE".to_string();
    }
    let exclude = rexhub_text::region::forum_exclude_specs_for_search(Some(&key), Some(region_map));
    let allow_sql = specs_or_sql(&allow);
    if exclude.is_empty() {
        return format!("AND {allow_sql}");
    }
    format!("AND (({allow_sql}) AND (NOT {}))", specs_or_sql(&exclude))
}
