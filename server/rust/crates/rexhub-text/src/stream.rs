//! Short-drama stream token signing and HLS playlist helpers.
//!
//! Ports `app/rexhub/routers/shortdrama.py` (`sign_stream_token`, `verify_stream_token`)
//! and `app/rexhub/routers/drama_hub.py` (`hls_with_vod_type`, `_validate_sub`, `_sub_url`,
//! `_rewrite_playlist`) with explicit key/time injection for pure in-memory use.

use hmac::{Hmac, Mac};
use regex::Regex;
use sha2::Sha256;
use std::sync::LazyLock;
use subtle::ConstantTimeEq;
use unicode_normalization::UnicodeNormalization;

use crate::pyutil::py_trim;

type HmacSha256 = Hmac<Sha256>;

pub const STREAM_TOKEN_TTL: i64 = 6 * 3600;

const SCHEME_CHARS: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+-.";

fn is_c0_or_space(c: char) -> bool {
    (c as u32) <= 0x20
}

fn is_in_list(list: &[&str], s: &str) -> bool {
    list.contains(&s)
}

fn uses_relative(scheme: &str) -> bool {
    is_in_list(
        &[
            "", "file", "ftp", "gopher", "http", "https", "imap", "mms", "nntp", "prospero",
            "rtsp", "rtsps", "rtspu", "sftp", "shttp", "svn", "svn+ssh", "wais", "ws", "wss",
        ],
        scheme,
    )
}

fn uses_netloc(scheme: &str) -> bool {
    is_in_list(
        &[
            "",
            "file",
            "ftp",
            "git",
            "git+ssh",
            "gopher",
            "http",
            "https",
            "imap",
            "itms-services",
            "mms",
            "nfs",
            "nntp",
            "prospero",
            "rsync",
            "rtsp",
            "rtsps",
            "rtspu",
            "sftp",
            "shttp",
            "snews",
            "svn",
            "svn+ssh",
            "telnet",
            "wais",
            "ws",
            "wss",
        ],
        scheme,
    )
}

fn uses_params(scheme: &str) -> bool {
    is_in_list(
        &[
            "", "ftp", "hdl", "http", "https", "imap", "mms", "prospero", "rtsp", "rtsps", "rtspu",
            "sftp", "shttp", "sip", "sips", "tel",
        ],
        scheme,
    )
}

struct SplitUrl {
    scheme: String,
    netloc: String,
    path: String,
    query: String,
    fragment: String,
}

struct ParseUrl {
    scheme: String,
    netloc: String,
    path: String,
    params: String,
    query: String,
    fragment: String,
}

fn check_bracketed_netloc(netloc: &str) -> Result<(), ()> {
    let hostport = netloc.rsplit_once('@').map(|(_, r)| r).unwrap_or(netloc);
    if let Some(open) = hostport.find('[') {
        if open > 0 {
            return Err(());
        }
        let after_open = &hostport[1..];
        let close = after_open.find(']').ok_or(())?;
        let hostname = &after_open[..close];
        let port = &after_open[close + 1..];
        if !port.is_empty() && !port.starts_with(':') {
            return Err(());
        }
        if !hostname.starts_with('v') && hostname.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(());
        }
    }
    Ok(())
}

fn check_netloc_nfkc(netloc: &str) -> Result<(), ()> {
    if netloc.is_empty() || netloc.is_ascii() {
        return Ok(());
    }
    let n: String = netloc
        .chars()
        .filter(|c| !matches!(c, '@' | ':' | '#' | '?'))
        .collect();
    let n2: String = n.nfkc().collect();
    if n == n2 {
        return Ok(());
    }
    if n2.chars().any(|c| matches!(c, '/' | '?' | '#' | '@' | ':')) {
        return Err(());
    }
    Ok(())
}

fn split_netloc(s: &str) -> (&str, &str) {
    let mut end = s.len();
    for c in ['/', '?', '#'] {
        if let Some(p) = s.find(c) {
            end = end.min(p);
        }
    }
    (&s[..end], &s[end..])
}

/// Python 3.12 `urllib.parse.urlsplit` (`allow_fragments=True`).
fn py_urlsplit(url: &str, default_scheme: &str) -> Result<SplitUrl, ()> {
    let cleaned = url.trim_start_matches(is_c0_or_space);
    let cleaned: String = cleaned
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let mut scheme = default_scheme
        .trim_matches(is_c0_or_space)
        .replace(['\t', '\r', '\n'], "");
    let mut rest: &str = cleaned.as_str();
    if let Some(colon) = rest.find(':') {
        let prefix = &rest[..colon];
        if colon > 0
            && prefix
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            && prefix.chars().all(|c| SCHEME_CHARS.contains(c))
        {
            scheme = prefix.to_lowercase();
            rest = &rest[colon + 1..];
        }
    }
    let mut netloc = String::new();
    if rest.starts_with("//") {
        let (nl, tail) = split_netloc(&rest[2..]);
        netloc = nl.to_string();
        rest = tail;
        if netloc.contains('[') != netloc.contains(']') {
            return Err(());
        }
        if netloc.contains('[') {
            check_bracketed_netloc(&netloc)?;
        }
    }
    let mut fragment = String::new();
    if let Some(hash) = rest.find('#') {
        fragment = rest[hash + 1..].to_string();
        rest = &rest[..hash];
    }
    let mut query = String::new();
    if let Some(q) = rest.find('?') {
        query = rest[q + 1..].to_string();
        rest = &rest[..q];
    }
    check_netloc_nfkc(&netloc)?;
    Ok(SplitUrl {
        scheme,
        netloc,
        path: rest.to_string(),
        query,
        fragment,
    })
}

fn split_params(path: &str) -> (&str, &str) {
    let idx = if let Some(slash) = path.rfind('/') {
        path[slash..].find(';').map(|i| slash + i)
    } else {
        path.find(';')
    };
    match idx {
        Some(i) => (&path[..i], &path[i + 1..]),
        None => (path, ""),
    }
}

fn py_urlparse(url: &str, default_scheme: &str) -> Result<ParseUrl, ()> {
    let s = py_urlsplit(url, default_scheme)?;
    let (path, params) = if uses_params(&s.scheme) && s.path.contains(';') {
        let (p, pm) = split_params(&s.path);
        (p.to_string(), pm.to_string())
    } else {
        (s.path, String::new())
    };
    Ok(ParseUrl {
        scheme: s.scheme,
        netloc: s.netloc,
        path,
        params,
        query: s.query,
        fragment: s.fragment,
    })
}

fn py_urlunparse(
    scheme: &str,
    netloc: &str,
    path: &str,
    params: &str,
    query: &str,
    fragment: &str,
) -> String {
    let mut u = path.to_string();
    if !params.is_empty() {
        u = format!("{u};{params}");
    }
    if !netloc.is_empty() {
        if !u.is_empty() && !u.starts_with('/') {
            u = format!("/{u}");
        }
        u = format!("//{netloc}{u}");
    } else if u.starts_with("//")
        || (!scheme.is_empty() && uses_netloc(scheme) && (u.is_empty() || u.starts_with('/')))
    {
        u = format!("//{u}");
    }
    if !scheme.is_empty() {
        u = format!("{scheme}:{u}");
    }
    if !query.is_empty() {
        u = format!("{u}?{query}");
    }
    if !fragment.is_empty() {
        u = format!("{u}#{fragment}");
    }
    u
}

/// Python 3.12 `urllib.parse.urljoin(base, url)` (`None` corresponds to Python `ValueError`).
pub fn py_urljoin(base: &str, url: &str) -> Option<String> {
    py_urljoin_inner(base, url).ok()
}

fn py_urljoin_inner(base: &str, url: &str) -> Result<String, ()> {
    if base.is_empty() {
        return Ok(url.to_string());
    }
    if url.is_empty() {
        return Ok(base.to_string());
    }
    let b = py_urlparse(base, "")?;
    let u = py_urlparse(url, &b.scheme)?;

    if u.scheme != b.scheme || !uses_relative(&u.scheme) {
        return Ok(url.to_string());
    }
    let mut netloc = u.netloc.clone();
    if uses_netloc(&u.scheme) && !netloc.is_empty() {
        return Ok(py_urlunparse(
            &u.scheme,
            &netloc,
            &u.path,
            &u.params,
            &u.query,
            &u.fragment,
        ));
    }
    if netloc.is_empty() {
        netloc = b.netloc.clone();
    }

    if u.path.is_empty() && u.params.is_empty() {
        let query = if u.query.is_empty() {
            &b.query
        } else {
            &u.query
        };
        return Ok(py_urlunparse(
            &u.scheme,
            &netloc,
            &b.path,
            &b.params,
            query,
            &u.fragment,
        ));
    }

    let mut base_parts: Vec<&str> = b.path.split('/').collect();
    if base_parts.last().is_some_and(|last| !last.is_empty()) {
        base_parts.pop();
    }
    let path_segments: Vec<&str> = u.path.split('/').collect();
    let segments: Vec<&str> = if u.path.starts_with('/') {
        path_segments
    } else {
        let mut combined: Vec<&str> = base_parts;
        combined.extend(path_segments);
        if combined.len() > 2 {
            let mut filtered: Vec<&str> = Vec::with_capacity(combined.len());
            filtered.push(combined[0]);
            for s in &combined[1..combined.len() - 1] {
                if !s.is_empty() {
                    filtered.push(s);
                }
            }
            filtered.push(combined[combined.len() - 1]);
            filtered
        } else {
            combined
        }
    };

    let mut resolved: Vec<&str> = Vec::new();
    for seg in &segments {
        if *seg == ".." {
            resolved.pop();
        } else if *seg == "." {
            continue;
        } else {
            resolved.push(seg);
        }
    }
    if segments
        .last()
        .is_some_and(|last| *last == "." || *last == "..")
    {
        resolved.push("");
    }
    let joined = resolved.join("/");
    let joined = if joined.is_empty() {
        "/"
    } else {
        joined.as_str()
    };
    Ok(py_urlunparse(
        &u.scheme,
        &netloc,
        joined,
        &u.params,
        &u.query,
        &u.fragment,
    ))
}

/// Python `urllib.parse.quote(s, safe='')` (UTF-8 percent encoding, uppercase hex).
pub fn py_quote_no_safe(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '~') {
            out.push(c);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0xf) as usize] as char);
        }
    }
    out
}

/// Python `urllib.parse.quote_plus` (space -> `+`, unreserved `A-Za-z0-9_.-~` kept).
pub fn py_quote_plus(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        let c = *b as char;
        if *b == b' ' {
            out.push('+');
        } else if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '~') {
            out.push(c);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0xf) as usize] as char);
        }
    }
    out
}

fn py_parse_int_i128(s: &str) -> Option<i128> {
    let t = py_trim(s);
    if t.is_empty() {
        return None;
    }
    let (sign_part, digits_part) = match t.as_bytes()[0] {
        b'+' | b'-' => (&t[..1], &t[1..]),
        _ => ("", t),
    };
    if digits_part.is_empty() {
        return None;
    }
    let bytes = digits_part.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if b.is_ascii_digit() {
            continue;
        }
        if *b == b'_'
            && i > 0
            && i + 1 < bytes.len()
            && bytes[i - 1].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
        {
            continue;
        }
        return None;
    }
    let clean = format!("{sign_part}{}", digits_part.replace('_', ""));
    clean.parse::<i128>().ok()
}

fn hmac_sha256_hex(key: &[u8], payload: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts arbitrary key length");
    mac.update(payload.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// `shortdrama.sign_stream_token` with explicit HMAC key and `time.time()` value.
pub fn sign_stream_token_with(user_id: &str, key: &[u8], now_ts: f64) -> String {
    let exp = (now_ts as i64).saturating_add(STREAM_TOKEN_TTL);
    let payload = format!("{user_id}.{exp}");
    let sig = hmac_sha256_hex(key, &payload);
    format!("{payload}.{sig}")
}

/// `shortdrama.verify_stream_token` with explicit HMAC key and `time.time()` value.
///
/// Expiry check is strictly `exp < int(now_ts)` (tokens are valid at `exp == int(now_ts)`).
pub fn verify_stream_token_with(raw: Option<&str>, key: &[u8], now_ts: f64) -> Option<String> {
    let text = py_trim(raw.unwrap_or(""));
    if text.is_empty() {
        return None;
    }
    let parts: Vec<&str> = text.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let (uid, exp_text, sig) = (parts[0], parts[1], parts[2]);
    let exp = py_parse_int_i128(exp_text)?;
    let now_int = (now_ts as i64) as i128;
    if exp < now_int {
        return None;
    }
    let payload = format!("{uid}.{exp_text}");
    let expected = hmac_sha256_hex(key, &payload);
    if !bool::from(sig.as_bytes().ct_eq(expected.as_bytes())) {
        return None;
    }
    if uid.is_empty() {
        None
    } else {
        Some(uid.to_string())
    }
}

fn is_py_linebreak(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r'
            | '\u{b}'
            | '\u{c}'
            | '\u{1c}'
            | '\u{1d}'
            | '\u{1e}'
            | '\u{85}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

fn splitlines_keepends(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut iter = text.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if is_py_linebreak(ch) {
            let mut end = idx + ch.len_utf8();
            if ch == '\r'
                && let Some(&(_, '\n')) = iter.peek()
            {
                iter.next();
                end += 1;
            }
            out.push(&text[start..end]);
            start = end;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

fn decode_utf8_ignore(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut rem = bytes;
    while !rem.is_empty() {
        match std::str::from_utf8(rem) {
            Ok(s) => {
                out.push_str(s);
                break;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                // SAFETY: prefix up to valid_up_to is valid UTF-8 per Utf8Error contract.
                out.push_str(unsafe { std::str::from_utf8_unchecked(&rem[..valid]) });
                let skip = e.error_len().unwrap_or(rem.len() - valid);
                rem = &rem[valid + skip..];
            }
        }
    }
    out
}

/// `drama_hub.hls_with_vod_type(first, content_length)`:
/// returns `Some(bytes)` when VOD header was inserted, or `None` when unchanged/not applicable.
pub fn hls_with_vod_type(first: &[u8], content_length: Option<&str>) -> Option<Vec<u8>> {
    let expected: i128 = content_length
        .filter(|s| !s.is_empty())
        .and_then(py_parse_int_i128)
        .unwrap_or(-1);
    if expected > first.len() as i128 {
        return None;
    }
    let text = decode_utf8_ignore(first);
    if !text.contains("#EXTM3U") || !text.contains("#EXT-X-ENDLIST") {
        return None;
    }
    if text.contains("#EXT-X-PLAYLIST-TYPE") {
        return None;
    }
    let mut lines = splitlines_keepends(&text);
    let mut insert_at = None;
    for (index, line) in lines.iter().enumerate() {
        let stripped = py_trim(line);
        if stripped.is_empty() {
            continue;
        }
        if stripped.starts_with("#EXTINF") || !stripped.starts_with('#') {
            insert_at = Some(index);
            break;
        }
    }
    let idx = insert_at?;
    lines.insert(idx, "#EXT-X-PLAYLIST-TYPE:VOD\n");
    Some(lines.concat().into_bytes())
}

/// `drama_hub._validate_sub(ctx, sub)` with `ctx.base` given explicitly.
///
/// Returns `Ok(target)` on success or `Err(status)` (`400`) on rejection.
pub fn validate_sub(hub_base: &str, sub: &str) -> Result<String, u16> {
    let target = py_trim(sub);
    let parsed = py_urlparse(target, "").map_err(|()| 400u16)?;
    let base = py_urlparse(hub_base, "").map_err(|()| 400u16)?;
    let base_path_trimmed = base.path.trim_end_matches('/');
    let prefix = format!("{base_path_trimmed}/api/");
    if (parsed.scheme != "http" && parsed.scheme != "https")
        || parsed.netloc != base.netloc
        || !parsed.path.starts_with(&prefix)
    {
        return Err(400);
    }
    Ok(target.to_string())
}

/// `drama_hub._sub_url(ctx, episode_id, target, token_query)` with explicit `hub_base`.
pub fn sub_url(
    hub_base: &str,
    site: &str,
    episode_id: &str,
    target: &str,
    token_query: &str,
) -> String {
    if !target.starts_with(&format!("{hub_base}/api/")) {
        return target.to_string();
    }
    let mut query = format!("sub={}", py_quote_plus(target));
    if !token_query.is_empty() {
        query.push_str(&format!("&token={}", py_quote_plus(token_query)));
    }
    format!(
        "/api/shortdrama/{}/episodes/{}/stream?{}",
        py_quote_no_safe(site),
        py_quote_no_safe(episode_id),
        query
    )
}

/// Alias of [`sub_url`] (explicit `hub_base` corresponds to `ctx.base`).
pub fn default_sub_url(
    hub_base: &str,
    site: &str,
    episode_id: &str,
    target: &str,
    token_query: &str,
) -> String {
    sub_url(hub_base, site, episode_id, target, token_query)
}

static URI_ATTR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(URI=")([^"]+)(")"#).unwrap());

/// `drama_hub._rewrite_playlist(text, base_url, wrap)`.
pub fn rewrite_playlist<F>(text: &str, base_url: &str, wrap: F) -> String
where
    F: Fn(&str) -> String,
{
    let resolve = |raw: &str| py_urljoin(base_url, raw).unwrap_or_default();

    let after_uri = URI_ATTR_RE.replace_all(text, |caps: &regex::Captures<'_>| {
        let g1 = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let g2 = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let g3 = caps.get(3).map(|m| m.as_str()).unwrap_or("");
        let target = resolve(g2);
        if target.is_empty() {
            format!("{g1}{g2}{g3}")
        } else {
            format!("{g1}{}{g3}", wrap(&target))
        }
    });

    // Python re.sub(r"^(?!#)(.+)$", line, text, flags=re.M): lines are separated by '\n' only,
    // and group(1) includes any trailing '\r'.
    let mut out = String::with_capacity(after_uri.len());
    let mut first = true;
    for seg in after_uri.split('\n') {
        if !first {
            out.push('\n');
        }
        first = false;
        let non_hash_line = !seg.is_empty() && !seg.starts_with('#');
        if !non_hash_line {
            out.push_str(seg);
            continue;
        }
        let uri = py_trim(seg);
        if uri.is_empty() {
            out.push_str(seg);
            continue;
        }
        let target = resolve(uri);
        if target.is_empty() {
            out.push_str(seg);
        } else {
            out.push_str(&wrap(&target));
        }
    }
    out
}
