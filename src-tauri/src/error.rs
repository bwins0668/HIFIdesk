use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use thiserror::Error;

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("请先登录站点账号")]
    SiteAuthRequired,

    #[error("解压密码错误: {0}")]
    WrongArchivePassword(String),

    #[error("音频播放引擎不可用: {0}")]
    AudioEngineUnavailable(String),

    #[error("百度网盘未授权或登录已过期: {0}")]
    BaiduAuthRequired(String),

    #[error("磁盘可用空间不足：需要 {required_bytes} 字节，可用 {available_bytes} 字节")]
    DiskSpaceInsufficient {
        required_bytes: u64,
        available_bytes: u64,
    },

    #[error("安全校验未通过: {0}")]
    SecurityViolation(String),

    #[error("参数无效: {0}")]
    InvalidInput(String),

    #[error("未找到资源: {0}")]
    NotFound(String),

    #[error("网络请求失败: {0}")]
    Network(String),

    #[error("数据库错误: {0}")]
    Database(String),

    #[error("文件读写错误: {0}")]
    Io(String),

    #[error("数据解析失败: {0}")]
    Parse(String),

    #[error("本地凭据读写失败: {0}")]
    Crypto(String),

    #[error("辅助组件执行失败: {0}")]
    ExternalTool(String),

    #[error("任务已取消")]
    Cancelled,

    #[error("无线播放器配对码验证失败: {0}")]
    LanPinRequired(String),

    #[error("操作失败: {0}")]
    Internal(String),
}

impl AppError {
    pub fn code(&self) -> &'static str {
        match self {
            AppError::SiteAuthRequired => "SiteAuthRequired",
            AppError::WrongArchivePassword(_) => "WrongArchivePassword",
            AppError::AudioEngineUnavailable(_) => "AudioEngineUnavailable",
            AppError::BaiduAuthRequired(_) => "BaiduAuthRequired",
            AppError::DiskSpaceInsufficient { .. } => "DiskSpaceInsufficient",
            AppError::SecurityViolation(_) => "SecurityViolation",
            AppError::InvalidInput(_) => "InvalidInput",
            AppError::NotFound(_) => "NotFound",
            AppError::Network(_) => "Network",
            AppError::Database(_) => "Database",
            AppError::Io(_) => "Io",
            AppError::Parse(_) => "Parse",
            AppError::Crypto(_) => "Crypto",
            AppError::ExternalTool(_) => "ExternalTool",
            AppError::Cancelled => "Cancelled",
            AppError::LanPinRequired(_) => "LAN_PIN_REQUIRED",
            AppError::Internal(_) => "Internal",
        }
    }
}

impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut st = serializer.serialize_struct("IpcError", 2)?;
        st.serialize_field("code", self.code())?;
        st.serialize_field("message", &self.to_string())?;
        st.end()
    }
}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        AppError::Io(err.to_string())
    }
}

impl From<rusqlite::Error> for AppError {
    fn from(err: rusqlite::Error) -> Self {
        AppError::Database(err.to_string())
    }
}

impl From<reqwest::Error> for AppError {
    fn from(err: reqwest::Error) -> Self {
        AppError::Network(err.to_string())
    }
}

impl From<serde_json::Error> for AppError {
    fn from(err: serde_json::Error) -> Self {
        AppError::Parse(err.to_string())
    }
}

impl From<url::ParseError> for AppError {
    fn from(err: url::ParseError) -> Self {
        AppError::Parse(err.to_string())
    }
}
