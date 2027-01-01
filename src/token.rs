//! 令牌三件套：ensure / refresh / expiring。
//!
//! SCNet 的凭据是「会话 cookie + accessJwt」，由 7 天长效令牌换来的。
//! 网关取不到这三个方法就会报 501「插件不支持此操作」，
//! 界面上表现为「获取可用凭证失败」。
//!
//! 语义：
//!   token.ensure   → 回当前 accessJwt（快过期时先用 longToken 续一次）
//!   token.refresh  → 强制用 longToken 重换一次会话
//!   token.expiring → 会话是否临近过期（20 分钟窗口）

use agent2api_wasm_sdk::{account, json, Result, Value};

use crate::client;
use crate::session::Session;

fn secret_of(params: &Value) -> Result<Value> {
    let record = match params.get("account") {
        Some(record) if record.is_object() => record.clone(),
        _ => account()?,
    };
    Ok(record.get("secret").cloned().unwrap_or(Value::Null))
}

pub fn ensure(params: &Value) -> Result<Value> {
    let secret = secret_of(params)?;
    // 统一走 Session::ensure：会话过期时依次尝试「长效令牌续期」和
    // 「账号密码重登」，成功后的会话写进插件状态缓存（20 分钟窗口内复用）。
    let session = Session::ensure(&secret).map_err(agent2api_wasm_sdk::Error::new)?;
    Ok(json!(session.access_jwt))
}

/// 强制续期：与 ensure 同一条通道（宿主没有「写回账号 secret」的接口，
/// 续期结果只能落在插件状态里，见 session::Session::ensure）。
pub fn refresh(params: &Value) -> Result<Value> {
    let secret = secret_of(params)?;
    let session = Session::ensure(&secret).map_err(agent2api_wasm_sdk::Error::new)?;
    Ok(json!(session.access_jwt))
}

/// 会话是否临近过期。
///
/// ── 为什么恒 false ────────────────────────────────────────────
/// 网关的 `refresh_checked` 要求刷新前后账号记录的 `expiresAt` / `updatedAt`
/// 推进，而宿主的 `account.get` 是**只读**的 —— 插件写不回账号 secret，
/// 这条检查必然失败（502「凭证刷新未产生变化」）。所以 `metadata` 里声明
/// `refresh: false` 让后台维护跳过这家，续期交给每次真实调用时的
/// `Session::ensure`（内联续期，不依赖维护任务）。
pub fn expiring(_params: &Value) -> Value {
    json!(false)
}
