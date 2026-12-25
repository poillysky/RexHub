//! 115 save-target folder resolution (`app/rexhub/pan_targets.py`).

use serde_json::{Value, json};
use std::collections::HashMap;

use crate::classify::maker_kind_options;
use crate::pyutil::{py_str, py_trim, py_truthy};

const P115_SOURCES: [&str; 7] = ["search", "paste", "boards", "movie", "tv", "maker", "media"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Folder {
    cid: String,
    name: String,
}

impl Folder {
    fn to_json(&self) -> Value {
        json!({ "folderCid": self.cid, "folderName": self.name })
    }
}

fn legacy_alias(key: &str) -> Option<&'static str> {
    match key {
        "warehouse" => Some("search"),
        "makers" => Some("maker"),
        "japan_censored" | "japan_uncensored" | "japan_amateur" | "fc2" | "china" | "western" => {
            Some("maker")
        }
        _ => None,
    }
}

pub fn normalize_source(source: Option<&str>, region: Option<&str>) -> String {
    let key = py_trim(source.unwrap_or("")).to_lowercase();
    if P115_SOURCES.contains(&key.as_str()) {
        return key;
    }
    if let Some(alias) = legacy_alias(&key) {
        return alias.to_string();
    }
    if !py_trim(region.unwrap_or("")).is_empty() {
        return "maker".to_string();
    }
    "search".to_string()
}

fn py_or<'a>(vals: &[Option<&'a Value>]) -> Option<&'a Value> {
    vals.iter().copied().flatten().find(|v| py_truthy(v))
}

fn py_or_str(vals: &[Option<&Value>], default: &str) -> String {
    py_or(vals)
        .map(py_str)
        .unwrap_or_else(|| default.to_string())
}

fn target_usable(item: Option<&Value>) -> bool {
    let Some(obj) = item.and_then(Value::as_object) else {
        return false;
    };
    ["folder_cid", "folderCid", "folder_name", "folderName"]
        .iter()
        .any(|k| obj.get(*k).is_some_and(|v| !v.is_null()))
}

fn normalize_target_folder(item: Option<&Value>) -> Folder {
    let Some(obj) = item.and_then(Value::as_object) else {
        return Folder {
            cid: "0".to_string(),
            name: String::new(),
        };
    };
    let cid_raw = py_or_str(&[obj.get("folder_cid"), obj.get("folderCid")], "0");
    let cid_trim = py_trim(&cid_raw);
    let cid = if cid_trim.is_empty() { "0" } else { cid_trim }.to_string();
    let name_raw = py_or_str(&[obj.get("folder_name"), obj.get("folderName")], "");
    let name = py_trim(&name_raw).to_string();
    Folder { cid, name }
}

fn p115_targets_internal(raw: Option<&Value>) -> HashMap<&'static str, Folder> {
    let root = raw.and_then(Value::as_object);
    let empty_map = serde_json::Map::new();
    let get_root = |k: &str| root.and_then(|r| r.get(k));
    let legacy_cid_raw = py_or_str(&[get_root("folder_cid"), get_root("folderCid")], "0");
    let legacy_cid_trim = py_trim(&legacy_cid_raw);
    let legacy_cid = if legacy_cid_trim.is_empty() {
        "0"
    } else {
        legacy_cid_trim
    }
    .to_string();
    let legacy_name = py_trim(&py_or_str(
        &[get_root("folder_name"), get_root("folderName")],
        "",
    ))
    .to_string();
    let fallback = Folder {
        cid: legacy_cid,
        name: legacy_name,
    };

    let src = root
        .and_then(|r| r.get("targets"))
        .and_then(Value::as_object)
        .unwrap_or(&empty_map);
    let legacy = |keys: &[&str]| -> Option<Folder> {
        for k in keys {
            if target_usable(src.get(*k)) {
                return Some(normalize_target_folder(src.get(*k)));
            }
        }
        None
    };
    let legacy_media = legacy(&["media"]);
    let legacy_maker = legacy(&[
        "makers",
        "japan_censored",
        "japan_uncensored",
        "japan_amateur",
        "fc2",
        "china",
        "western",
    ]);

    let mut out: HashMap<&'static str, Folder> = HashMap::new();
    for key in P115_SOURCES {
        let item = src.get(key);
        let folder = if target_usable(item) {
            normalize_target_folder(item)
        } else if (key == "paste" || key == "boards") && out.contains_key("search") {
            out["search"].clone()
        } else if (key == "movie" || key == "tv") && legacy_media.is_some() {
            legacy_media.clone().unwrap()
        } else if key == "media" && target_usable(src.get("movie")) {
            normalize_target_folder(src.get("movie"))
        } else if key == "maker" && legacy_maker.is_some() {
            legacy_maker.clone().unwrap()
        } else {
            fallback.clone()
        };
        out.insert(key, folder);
    }
    out
}

pub fn p115_targets(raw: Option<&Value>) -> Value {
    let map = p115_targets_internal(raw);
    let mut obj = serde_json::Map::new();
    for key in P115_SOURCES {
        obj.insert(key.to_string(), map[key].to_json());
    }
    Value::Object(obj)
}

fn p115_maker_targets_internal(raw: Option<&Value>) -> HashMap<String, Folder> {
    let root = raw.and_then(Value::as_object);
    let empty_map = serde_json::Map::new();
    let mt1 = root
        .and_then(|r| r.get("maker_targets"))
        .and_then(Value::as_object);
    let src = mt1
        .or_else(|| {
            root.and_then(|r| r.get("makerTargets"))
                .and_then(Value::as_object)
        })
        .unwrap_or(&empty_map);

    let mut out = HashMap::new();
    for opt in maker_kind_options() {
        let rid = opt.id;
        let item = src.get(&rid);
        let folder = if target_usable(item) {
            normalize_target_folder(item)
        } else {
            Folder {
                cid: String::new(),
                name: String::new(),
            }
        };
        if !folder.cid.is_empty() || !folder.name.is_empty() {
            out.insert(rid, folder);
        } else {
            out.insert(
                rid,
                Folder {
                    cid: String::new(),
                    name: String::new(),
                },
            );
        }
    }
    out
}

pub fn p115_maker_targets(raw: Option<&Value>) -> Value {
    let map = p115_maker_targets_internal(raw);
    let mut obj = serde_json::Map::new();
    for opt in maker_kind_options() {
        let rid = opt.id;
        if let Some(f) = map.get(&rid) {
            obj.insert(rid, f.to_json());
        }
    }
    Value::Object(obj)
}

pub fn resolve_p115_folder(
    raw: Option<&Value>,
    source: Option<&str>,
    region: Option<&str>,
    maker_kind: Option<&str>,
    folder_cid: Option<&str>,
) -> (String, String) {
    let targets = p115_targets_internal(raw);
    if let Some(fc) = folder_cid {
        let trimmed = py_trim(fc);
        if !trimmed.is_empty() {
            let cid = if trimmed.is_empty() { "0" } else { trimmed }.to_string();
            for key in P115_SOURCES {
                let t = &targets[key];
                if t.cid == cid && !t.name.is_empty() {
                    return (cid, t.name.clone());
                }
            }
            return (cid, String::new());
        }
    }

    let key = normalize_source(source, region);
    if key == "movie" || key == "tv" {
        let t = &targets[key.as_str()];
        if t.name.is_empty()
            && (t.cid.is_empty() || t.cid == "0")
            && let Some(m) = targets.get("media")
            && (!m.cid.is_empty() || !m.name.is_empty())
        {
            let cid = if m.cid.is_empty() {
                "0".to_string()
            } else {
                m.cid.clone()
            };
            return (cid, m.name.clone());
        }
    }
    if key == "maker" {
        let mut kind = py_trim(maker_kind.unwrap_or("")).to_string();
        if kind.is_empty() && region.is_some_and(|r| !r.is_empty()) {
            kind = py_trim(region.unwrap_or("")).to_lowercase();
        }
        if !kind.is_empty() {
            let maker_targets = p115_maker_targets_internal(raw);
            if let Some(kt) = maker_targets.get(&kind)
                && (!kt.cid.is_empty() || !kt.name.is_empty())
            {
                let cid = if kt.cid.is_empty() {
                    "0".to_string()
                } else {
                    kt.cid.clone()
                };
                return (cid, kt.name.clone());
            }
        }
    }
    let t = &targets[key.as_str()];
    (t.cid.clone(), t.name.clone())
}
