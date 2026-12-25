//! Pure helpers for Aliyun OSS V1 signing and URL construction (ported from `p115oss`).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use chrono::Utc;
use hmac::{Hmac, Mac};
use sha1::Sha1;

use crate::crypto::python_urlencode;

pub type HmacSha1 = Hmac<Sha1>;

pub const DEFAULT_OSS_BUCKET: &str = "fhnfile";
pub const DEFAULT_OSS_ENDPOINT: &str = "http://oss-cn-shenzhen.aliyuncs.com";
pub const MIN_PART_SIZE: u64 = 1024 * 100;
pub const MAX_PART_COUNT: u64 = 10_000;

const SUBRESOURCE_KEYS: &[&str] = &[
    "acl",
    "append",
    "callback",
    "callback-var",
    "comp",
    "cors",
    "delete",
    "lifecycle",
    "location",
    "logging",
    "metaQuery",
    "objectInfo",
    "objectMeta",
    "partNumber",
    "policy",
    "position",
    "referer",
    "requestPayment",
    "response-content-disposition",
    "response-content-type",
    "security-token",
    "sequential",
    "stat",
    "tagging",
    "uploadId",
    "uploads",
    "versionId",
    "versioning",
    "versions",
    "x-oss-process",
];

/// `p115oss.upload.determine_partsize`: minimum 100 KiB, at most 10^4 parts (powers-of-two scaled).
pub fn determine_partsize(size: u64) -> u64 {
    if size <= MIN_PART_SIZE {
        return MIN_PART_SIZE;
    }
    let n = size.div_ceil(MAX_PART_COUNT);
    let mut partsize = MIN_PART_SIZE;
    while partsize < n {
        partsize <<= 1;
    }
    partsize
}

pub fn gmt_now() -> String {
    Utc::now().format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// Build OSS target URL and signing bucket/host information.
/// - For normal domains (`oss-cn-shenzhen.aliyuncs.com`), uses virtual-hosted style
///   `{scheme}://{bucket}.{host}/{key}` like `p115oss.oss_url`.
/// - For IP literals or `localhost` (local mock servers), uses path-style
///   `{scheme}://{host}:{port}/{bucket}/{key}` so requests hit the mock server directly.
pub fn oss_object_url(endpoint: &str, bucket: &str, key: &str) -> String {
    let normalized = if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
        endpoint.to_string()
    } else {
        format!("http://{endpoint}")
    };
    if let Ok(parsed) = url::Url::parse(&normalized) {
        let host = parsed.host_str().unwrap_or("oss-cn-shenzhen");
        let is_local = host == "localhost" || host.parse::<std::net::IpAddr>().is_ok();
        if is_local {
            let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
            return format!(
                "{}://{}{}/{}/{}",
                parsed.scheme(),
                host,
                port,
                bucket,
                key.trim_start_matches('/')
            );
        }
        let host_full = if host.contains('.') {
            host.to_string()
        } else {
            format!("{host}.aliyuncs.com")
        };
        return format!(
            "{}://{}.{}{}/{}",
            parsed.scheme(),
            bucket,
            host_full,
            parsed.port().map(|p| format!(":{p}")).unwrap_or_default(),
            key.trim_start_matches('/')
        );
    }
    format!("{}/{}", normalized.trim_end_matches('/'), key)
}

pub fn hmac_sha1_base64(key: &[u8], data: &[u8]) -> String {
    let mut mac = <HmacSha1 as Mac>::new_from_slice(key).unwrap_or_else(|_| unreachable!());
    mac.update(data);
    BASE64_STD.encode(mac.finalize().into_bytes())
}

/// Compute OSS V1 signed headers for a request.
/// `canonical_resource` must be `/{bucket}/{key}` (without leading query), and `query`
/// is the list of URL query pairs (filtered to subresources and sorted when signing).
pub fn oss_sign_headers(
    access_key_id: &str,
    access_key_secret: &str,
    security_token: &str,
    method: &str,
    canonical_resource: &str,
    query: &[(String, String)],
    extra_headers: &[(String, String)],
) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = extra_headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect();
    let upsert = |headers: &mut Vec<(String, String)>, k: &str, v: String| {
        if let Some(slot) = headers.iter_mut().find(|(hk, _)| hk == k) {
            slot.1 = v;
        } else {
            headers.push((k.to_string(), v));
        }
    };
    upsert(
        &mut headers,
        "x-oss-security-token",
        security_token.to_string(),
    );
    let date = headers
        .iter()
        .find(|(k, _)| k == "x-oss-date" || k == "date")
        .map(|(_, v)| v.clone())
        .unwrap_or_else(gmt_now);
    upsert(&mut headers, "date", date.clone());

    let get_header = |key: &str| -> String {
        headers
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let content_md5 = get_header("content-md5");
    let content_type = get_header("content-type");

    let mut oss_headers: Vec<(&str, &str)> = headers
        .iter()
        .filter(|(k, _)| k.starts_with("x-oss-"))
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    oss_headers.sort_by(|a, b| a.0.cmp(b.0));
    let oss_canonical = oss_headers
        .iter()
        .map(|(k, v)| format!("{k}:{v}"))
        .collect::<Vec<_>>()
        .join("\n");

    let mut subresources: Vec<(String, String)> = query
        .iter()
        .filter(|(k, _)| SUBRESOURCE_KEYS.contains(&k.as_str()))
        .cloned()
        .collect();
    subresources.sort();
    let sub_qs = python_urlencode(&subresources);
    let sub_suffix = if sub_qs.is_empty() {
        String::new()
    } else {
        format!("?{sub_qs}")
    };

    let string_to_sign = format!(
        "{}\n{}\n{}\n{}\n{}\n{}{}",
        method.to_ascii_uppercase(),
        content_md5,
        content_type,
        date,
        oss_canonical,
        canonical_resource,
        sub_suffix
    );
    let sig = hmac_sha1_base64(access_key_secret.as_bytes(), string_to_sign.as_bytes());
    upsert(
        &mut headers,
        "authorization",
        format!("OSS {access_key_id}:{sig}"),
    );
    headers
}

pub fn xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim().to_string())
}
