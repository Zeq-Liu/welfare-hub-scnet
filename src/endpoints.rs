//! SCNet（超算互联网）的地址与客户端指纹。

pub const PROVIDER: &str = "scnet";
pub const LABEL: &str = "SCNet 超算互联网";
pub const ORDER: i64 = 40;

/// 平台面（登录、账户、密钥、活动）。
pub const WEB_ORIGIN: &str = "https://www.scnet.cn";
/// 模型面（OpenAI 兼容）基址。
pub const API_ORIGIN: &str = "https://api.scnet.cn/api";

pub const CLIENT_VERSION: &str = "4.2.0";
pub const SOURCE: &str = "Electron";

/// 会话 JWT 的保守生命周期（上游实测 20 分钟）。
pub const SESSION_TTL_MS: i64 = 20 * 60 * 1000;
/// 长效令牌展示有效期（登录表单按 isSevenDaysValidity 提交）。
pub const LONG_TOKEN_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// 模型 Key 缓存：一小时内免平台面往返。
pub const KEY_CACHE_MS: i64 = 60 * 60 * 1000;

pub fn web(path: &str) -> String {
    format!("{WEB_ORIGIN}/acx{path}")
}

pub fn action(path: &str) -> String {
    format!("{WEB_ORIGIN}{path}")
}
