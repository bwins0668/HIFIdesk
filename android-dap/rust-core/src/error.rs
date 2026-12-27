use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use thiserror::Error;

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("需要登录母带曲库账号后才能访问")]
    SiteAuthRequired,

    #[error("压缩包解压密码错误或需要密码: {0}")]
    WrongArchivePassword(String),

    #[error("需要提供压缩包解压密码: {0}")]
    NeedPassword(String),

    #[error("本地音频播放引擎不可用: {0}")]
    AudioEngineUnavailable(String),

    #[error("百度网盘授权或登录状态无效: {0}")]
    BaiduAuthRequired(String),

    #[error("需要登录百度网盘以继续转存或云播: {0}")]
    NeedBaiduLogin(String),

    #[error("百度网盘触发安全验证，请完成验证后重试: {0}")]
    NeedCaptcha(String),

    #[error("存储可用空间不足：需要 {required_bytes} 字节，当前仅剩 {available_bytes} 字节")]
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

    #[error("凭据加解密失败: {0}")]
    Crypto(String),

    #[error("外部工具执行失败: {0}")]
    ExternalTool(String),

    #[error("任务已取消")]
    Cancelled,

    #[error("内部错误: {0}")]
    Internal(String),
}

impl AppError {
    /// Canonical machine-readable error code shared across Rust JNI and Kotlin UI.
    pub fn code(&self) -> &'static str {
        match self {
            AppError::SiteAuthRequired => "SITE_AUTH_REQUIRED",
            AppError::WrongArchivePassword(_) | AppError::NeedPassword(_) => "NEED_PASSWORD",
            AppError::AudioEngineUnavailable(_) => "AUDIO_ENGINE_UNAVAILABLE",
            AppError::BaiduAuthRequired(_) | AppError::NeedBaiduLogin(_) => "NEED_BAIDU_LOGIN",
            AppError::NeedCaptcha(_) => "NEED_CAPTCHA",
            AppError::DiskSpaceInsufficient { .. } => "DISK_SPACE_INSUFFICIENT",
            AppError::SecurityViolation(_) => "SECURITY_VIOLATION",
            AppError::InvalidInput(_) => "INVALID_INPUT",
            AppError::NotFound(_) => "NOT_FOUND",
            AppError::Network(_) => "NETWORK",
            AppError::Database(_) => "DATABASE",
            AppError::Io(_) => "IO",
            AppError::Parse(_) => "PARSE",
            AppError::Crypto(_) => "CRYPTO",
            AppError::ExternalTool(_) => "EXTERNAL_TOOL",
            AppError::Cancelled => "CANCELLED",
            AppError::Internal(_) => "INTERNAL",
        }
    }

    pub fn is_baidu_auth(&self) -> bool {
        matches!(
            self,
            AppError::BaiduAuthRequired(_) | AppError::NeedBaiduLogin(_)
        )
    }

    pub fn is_password_required(&self) -> bool {
        matches!(
            self,
            AppError::WrongArchivePassword(_) | AppError::NeedPassword(_)
        )
    }

    pub fn to_jni_error_json(&self) -> String {
        serde_json::json!({
            "ok": false,
            "error": {
                "code": self.code(),
                "message": self.to_string(),
            }
        })
        .to_string()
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

impl From<jni::errors::Error> for AppError {
    fn from(err: jni::errors::Error) -> Self {
        AppError::Internal(format!("JNI error: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_match_contract() {
        assert_eq!(AppError::SiteAuthRequired.code(), "SITE_AUTH_REQUIRED");
        assert_eq!(
            AppError::NeedBaiduLogin("expired".into()).code(),
            "NEED_BAIDU_LOGIN"
        );
        assert_eq!(
            AppError::BaiduAuthRequired("expired".into()).code(),
            "NEED_BAIDU_LOGIN"
        );
        assert_eq!(
            AppError::NeedCaptcha("verify".into()).code(),
            "NEED_CAPTCHA"
        );
        assert_eq!(
            AppError::WrongArchivePassword("bad".into()).code(),
            "NEED_PASSWORD"
        );
        assert_eq!(
            AppError::NeedPassword("missing".into()).code(),
            "NEED_PASSWORD"
        );
        assert_eq!(
            AppError::AudioEngineUnavailable("no track".into()).code(),
            "AUDIO_ENGINE_UNAVAILABLE"
        );
        assert_eq!(AppError::Io("io".into()).code(), "IO");
        assert_eq!(AppError::Database("db".into()).code(), "DATABASE");
        assert_eq!(AppError::Crypto("ks".into()).code(), "CRYPTO");
        assert_eq!(
            AppError::SecurityViolation("zip-slip".into()).code(),
            "SECURITY_VIOLATION"
        );
        assert_eq!(AppError::InvalidInput("bad".into()).code(), "INVALID_INPUT");
        assert_eq!(AppError::Network("timeout".into()).code(), "NETWORK");
        assert_eq!(
            AppError::ExternalTool("lib7zz".into()).code(),
            "EXTERNAL_TOOL"
        );
        assert_eq!(AppError::Internal("boom".into()).code(), "INTERNAL");
    }

    #[test]
    fn error_serializes_with_code_and_message() {
        let err = AppError::NeedBaiduLogin("cookie expired".to_string());
        let val = serde_json::to_value(&err).unwrap();
        assert_eq!(val["code"], "NEED_BAIDU_LOGIN");
        assert!(val["message"].as_str().unwrap().contains("cookie expired"));

        let env: serde_json::Value = serde_json::from_str(&err.to_jni_error_json()).unwrap();
        assert_eq!(env["ok"], false);
        assert_eq!(env["error"]["code"], "NEED_BAIDU_LOGIN");
    }
}
