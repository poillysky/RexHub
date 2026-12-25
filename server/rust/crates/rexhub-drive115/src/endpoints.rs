use serde::{Deserialize, Serialize};

/// Base URLs for all 115 HTTP endpoints. Defaults point to production domains;
/// tests override every field (or use [`P115Endpoints::for_base`]) to a local mock server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct P115Endpoints {
    /// `https://webapi.115.com` — `/files`, `/share/*`, `/rb/delete` etc.
    pub webapi: String,
    /// `https://uplb.115.com` — `4.0/initupload.php`, `3.0/gettoken.php`, `3.0/getuploadinfo.php`.
    pub uplb: String,
    /// `https://proapi.115.com` — app endpoints (`user/info`, `user/space_info`, app download).
    pub proapi: String,
    /// `https://qrcodeapi.115.com` — QR token, scan status, scan result.
    pub qrcode: String,
    /// `https://passportapi.115.com` — passport endpoints.
    pub passport: String,
    /// `https://115.com` — `/web/lixian/` and `/?ct=offline&ac=space` web offline endpoints.
    pub lixian: String,
    /// `https://webapi.115.com` — base URL for `files/download` web direct-link route.
    pub download: String,
    /// `https://clouddownload.115.com` — `/web/` offline fallback endpoints.
    pub clouddownload: String,
    /// `https://my.115.com` — `proapi/3.0/index.php`.
    pub my: String,
    /// Default OSS endpoint host/URL (`http://oss-cn-shenzhen.aliyuncs.com`).
    pub oss_endpoint: String,
    /// `https://appversion.115.com` — `getMultiVer` 版本号查询（动态 iOS UA）。
    #[serde(default)]
    pub appversion: String,
    /// `https://life.115.com` — 生活相册图片链接接口。
    #[serde(default)]
    pub life: String,
    /// `https://q.115.com` — 图片预览图/缩略图跳转接口。
    #[serde(default)]
    pub q: String,
    /// `https://note.115.com` — 笔记图片链接接口。
    #[serde(default)]
    pub note: String,
}

impl Default for P115Endpoints {
    fn default() -> Self {
        Self {
            webapi: "https://webapi.115.com".to_string(),
            uplb: "https://uplb.115.com".to_string(),
            proapi: "https://proapi.115.com".to_string(),
            qrcode: "https://qrcodeapi.115.com".to_string(),
            passport: "https://passportapi.115.com".to_string(),
            lixian: "https://115.com".to_string(),
            download: "https://webapi.115.com".to_string(),
            clouddownload: "https://clouddownload.115.com".to_string(),
            my: "https://my.115.com".to_string(),
            oss_endpoint: "http://oss-cn-shenzhen.aliyuncs.com".to_string(),
            appversion: "https://appversion.115.com".to_string(),
            life: "https://life.115.com".to_string(),
            q: "https://q.115.com".to_string(),
            note: "https://note.115.com".to_string(),
        }
    }
}

impl P115Endpoints {
    /// Point all HTTP base URLs at a single base (e.g. a local mock server). `oss_endpoint`
    /// is also set so OSS URLs use this origin directly (path-style for IP/localhost hosts).
    pub fn for_base(base: impl Into<String>) -> Self {
        let base = base.into().trim_end_matches('/').to_string();
        Self {
            webapi: base.clone(),
            uplb: base.clone(),
            proapi: base.clone(),
            qrcode: base.clone(),
            passport: base.clone(),
            lixian: base.clone(),
            download: base.clone(),
            clouddownload: base.clone(),
            my: base.clone(),
            oss_endpoint: base.clone(),
            appversion: base.clone(),
            life: base.clone(),
            q: base.clone(),
            note: base,
        }
    }

    pub fn join(base: &str, path: &str) -> String {
        let base = base.trim_end_matches('/');
        if path.is_empty() {
            return base.to_string();
        }
        if path.starts_with('/') {
            format!("{base}{path}")
        } else {
            format!("{base}/{path}")
        }
    }
}
