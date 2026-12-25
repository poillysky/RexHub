//! Pure algorithm modules and HTTP client for 115 (`p115client` / RexHub backend port).

pub mod constants;
pub mod crypto;
pub mod pickcode;

pub mod account;
pub mod client;
pub mod cookies;
pub mod endpoints;
pub mod errno;
pub mod error;
pub mod files;
pub mod offline;
pub mod oss;
pub mod qr;
pub mod share;
pub mod stable;
pub mod upload;
pub mod vendor115;

pub mod lixianssp;
pub mod offline_web;
pub mod pic_url;
pub mod ua;

pub use client::{DownloadUrl, P115Client, P115ClientConfig};
pub use endpoints::P115Endpoints;
pub use error::{P115Error, P115Result};
pub use upload::{UploadOptions, UploadResult};

/// `drive115` 统一门面：RexHub 所有 115 网盘协议与业务 API 入口均从此命名空间访问。
/// 业务层不得绕过本模块自行拼接 115 域名、手写 RSA/ECDH 或裸发绕过风控限速的请求。
pub mod drive115 {
    pub use crate::{
        DownloadUrl, P115Client, P115ClientConfig, P115Endpoints, P115Error, P115Result,
        UploadOptions, UploadResult, account, client, constants, cookies, crypto, errno, error,
        files, lixianssp, offline, offline_web, oss, pic_url, pickcode, qr, share, stable, ua,
        upload, vendor115,
    };
}
