/// Collapse newlines and repeated semicolons into a clean `k=v; k2=v2` string.
pub fn normalize_cookie(cookie: &str) -> String {
    cookie
        .replace(['\r', '\n'], ";")
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

/// Extract one cookie value by exact key (case-insensitive fallback like Python `re.I`).
pub fn cookie_part(cookie: &str, key: &str) -> String {
    let norm = normalize_cookie(cookie);
    for part in norm.split(';') {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            return v.trim().to_string();
        }
    }
    String::new()
}

/// Numeric UID prefix of the `UID` cookie (`12345_xxx` -> `"12345"`).
pub fn extract_uid(cookie: &str) -> String {
    let raw = cookie_part(cookie, "UID");
    let digits: String = raw.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() { raw } else { digits }
}

/// Account-level cookies that may be updated from download endpoints; other cookies minted by
/// `/files/download` are short-lived per-file authorization cookies and must stay out of the
/// global cookie jar (aligned with 115master download authorization isolation).
pub fn is_account_cookie_name(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "uid" | "cid" | "seid" | "kid" | "phpsessid" | "session" | "sessionid"
    )
}

/// Extract the `name=value` pair from a single `Set-Cookie` header value.
pub fn set_cookie_pair(header_value: &str) -> Option<String> {
    let pair = header_value.split(';').next()?.trim();
    if pair.is_empty() || !pair.contains('=') {
        return None;
    }
    Some(pair.to_string())
}

/// Validate that `UID`, `CID`, `SEID` cookies exist (returns Chinese error text like Python).
pub fn require_cookie_parts(cookie: &str) -> Option<String> {
    let norm = normalize_cookie(cookie);
    for key in ["UID", "CID", "SEID"] {
        let found = norm.split(';').any(|part| {
            part.trim()
                .split_once('=')
                .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(key))
        });
        if !found {
            return Some(format!(
                "Cookie 缺少 {key}（需含 UID / CID / SEID，建议含 KID）"
            ));
        }
    }
    None
}

/// Ordered cookie map maintained by `P115Client` (no reqwest `cookie_store`).
#[derive(Clone, Debug, Default)]
pub struct CookieStore {
    entries: Vec<(String, String)>,
}

impl CookieStore {
    pub fn new(initial: &str) -> Self {
        let mut store = Self::default();
        store.set_from_str(initial);
        store
    }

    pub fn set_from_str(&mut self, cookie: &str) {
        let norm = normalize_cookie(cookie);
        for part in norm.split(';') {
            if let Some((k, v)) = part.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                if !k.is_empty() {
                    self.insert(k, v);
                }
            }
        }
    }

    pub fn insert(&mut self, key: &str, value: &str) {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value.to_string();
        } else {
            self.entries.push((key.to_string(), value.to_string()));
        }
    }

    /// Merge a single `Set-Cookie` header value (`name=value; Path=/; ...`).
    pub fn merge_set_cookie(&mut self, header_value: &str) {
        let Some(first) = header_value.split(';').next() else {
            return;
        };
        let Some((name, value)) = first.split_once('=') else {
            return;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() {
            return;
        }
        let expired = header_value.to_ascii_lowercase().contains("max-age=0");
        if expired {
            self.entries.retain(|(k, _)| k != name);
        } else {
            self.insert(name, value);
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    pub fn header_value(&self) -> String {
        self.entries
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn to_map(&self) -> std::collections::BTreeMap<String, String> {
        self.entries.iter().cloned().collect()
    }
}
