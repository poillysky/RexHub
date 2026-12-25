use serde_json::Value;
use thiserror::Error;

use crate::crypto::CryptoError;
use crate::pickcode::PickcodeError;

#[derive(Debug, Error)]
pub enum P115Error {
    #[error("{0}")]
    Message(String),
    #[error("网络请求失败: {0}")]
    Network(String),
    #[error("HTTP {status}: {message}")]
    Http { status: u16, message: String },
    #[error("{message}")]
    Api {
        errno: Option<i64>,
        message: String,
        raw: Value,
    },
    #[error(
        "115 风控冷却中，请 {retry_after_secs} 秒后再试（需要验证码，请先在 115 网页「云下载」通过验证）"
    )]
    CircuitOpen { retry_after_secs: u64 },
    #[error("115 请求受限（{reason}），请 {retry_after_secs} 秒后再试")]
    RequestLimited {
        reason: String,
        retry_after_secs: u64,
    },
    #[error("数据解密失败: {0}")]
    Crypto(String),
    #[error("响应解析失败: {0}")]
    Decode(String),
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
}

pub type P115Result<T> = Result<T, P115Error>;

impl P115Error {
    pub fn message(msg: impl Into<String>) -> Self {
        Self::Message(msg.into())
    }

    pub fn api(errno: Option<i64>, message: impl Into<String>, raw: Value) -> Self {
        Self::Api {
            errno,
            message: message.into(),
            raw,
        }
    }

    pub fn errno(&self) -> Option<i64> {
        match self {
            Self::Api { errno, .. } => *errno,
            _ => None,
        }
    }

    pub fn is_risk_control(&self) -> bool {
        matches!(self, Self::CircuitOpen { .. } | Self::RequestLimited { .. })
            || self.errno() == Some(911)
    }

    pub fn is_auth_error(&self) -> bool {
        matches!(self.errno(), Some(-1 | 99 | 990001 | 40101032))
    }
}

impl From<reqwest::Error> for P115Error {
    fn from(err: reqwest::Error) -> Self {
        Self::Network(err.without_url().to_string())
    }
}

impl From<CryptoError> for P115Error {
    fn from(err: CryptoError) -> Self {
        Self::Crypto(err.to_string())
    }
}

impl From<PickcodeError> for P115Error {
    fn from(err: PickcodeError) -> Self {
        Self::Message(format!("pickcode 解析失败: {err}"))
    }
}
