//! 平台会话：Cookie + 双 JWT + 长效令牌。

use agent2api_wasm_sdk::{json, Value};

use crate::endpoints;

#[derive(Clone, Debug, Default)]
pub struct Session {
    pub cookie: String,
    pub access_jwt: String,
    pub refresh_jwt: String,
    pub long_token: String,
    pub user_id: String,
    pub user_name: String,
    pub issued_at: i64,
    /// 登录用的账号（用户名 / 手机号）。存下来是为了凭据过期后能自动重登。
    pub username: String,
    /// 登录密码（明文，随账号 secret 一起加密落库）。
    ///
    /// 为什么必须存：SCNet 的平台会话 20 分钟、长效令牌也会被服务端作废（1015），
    /// 只有账号密码是「永远能换出新会话」的那把钥匙。不存密码的话，
    /// 令牌一死就只能人工重登。
    pub password: String,
}

fn text(secret: &Value, key: &str) -> String {
    secret
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

impl Session {
    pub fn from_secret(secret: &Value) -> Result<Session, String> {
        let cookie = text(secret, "cookie");
        let access_jwt = text(secret, "accessJwt");
        if cookie.is_empty() || access_jwt.is_empty() {
            return Err("账号缺少平台会话（cookie / accessJwt），请重新登录".to_string());
        }
        Ok(Session {
            cookie,
            access_jwt,
            refresh_jwt: text(secret, "refreshJwt"),
            long_token: text(secret, "longToken"),
            user_id: text(secret, "userId"),
            user_name: text(secret, "userName"),
            issued_at: secret.get("issuedAt").and_then(Value::as_i64).unwrap_or(0),
            username: text(secret, "username"),
            password: text(secret, "password"),
        })
    }

    /// 会话是否还能直接用（保守 20 分钟窗口）。
    pub fn usable(&self) -> bool {
        if self.cookie.is_empty() || self.access_jwt.is_empty() {
            return false;
        }
        if self.issued_at <= 0 {
            return true;
        }
        agent2api_wasm_sdk::now() - self.issued_at < endpoints::SESSION_TTL_MS
    }

    /// 取一个**可用的**会话：快过期/已过期时先用长效令牌换新的。
    ///
    /// 为什么必须有这一步：平台会话只有 20 分钟，而余额查询、模型目录都靠它。
    /// 不续期的话，登录 20 分钟后所有平台面接口一律 401「用户未登录!」，
    /// 界面把钱显示成「免费模型可用」，看起来像没额度。
    ///
    /// 续期失败不吞错：把上游原话带出去，让人知道要重新登录。
    pub fn ensure(secret: &Value) -> Result<Session, String> {
        let current = Session::from_secret(secret)?;
        if current.usable() {
            return Ok(current);
        }
        // 宿主没有「写回账号 secret」的接口，续期后的会话只能存在插件状态里。
        // 不缓存的话，20 分钟窗口一过，每次余额查询 / 每条对话都要多打一次
        // 续期请求（对话是热路径，翻倍延迟不可接受）。
        if let Some(cached) = cached_session() {
            return Ok(cached);
        }

        // ── 一级续期：长效令牌换新会话 ──────────────────────────────
        // 服务端会给新令牌（parse_session 负责接住），所以只要这条能走通，
        // 令牌就会一直顺延下去。
        let mut long_token_error = String::new();
        if !current.long_token.is_empty() {
            match crate::client::login_form(
                "/ac/api/auth/loginDesktopClientByToken.action",
                &[
                    ("desktopToken", current.long_token.as_str()),
                    ("sensors_anon_id", ""),
                ],
            ) {
                Ok((data, cookie)) => {
                    match crate::login::parse_session(&data, &cookie) {
                        Ok(mut renewed) => {
                            if renewed.long_token.is_empty() {
                                renewed.long_token = current.long_token.clone();
                            }
                            if renewed.refresh_jwt.is_empty() {
                                renewed.refresh_jwt = current.refresh_jwt.clone();
                            }
                            if renewed.user_id.is_empty() {
                                renewed.user_id = current.user_id.clone();
                            }
                            if renewed.user_name.is_empty() {
                                renewed.user_name = current.user_name.clone();
                            }
                            renewed.username = current.username.clone();
                            renewed.password = current.password.clone();
                            renewed.issued_at = agent2api_wasm_sdk::now();
                            remember_session(&renewed);
                            return Ok(renewed);
                        }
                        Err(error) => long_token_error = error.message,
                    }
                }
                Err(error) => {
                    long_token_error = match &error.code {
                        Some(code) => format!("SCNet 平台错误 {code}：{}", error.message),
                        None => format!("SCNet 平台错误：{}", error.message),
                    }
                }
            }
        }

        // ── 二级续期：账号密码重登 ──────────────────────────────────
        // 长效令牌也会被服务端作废（实测 1015「token is invalid or expired」）。
        // 账号密码是唯一「永远换得出新会话」的凭据，所以只要存了它，
        // 这里就能自愈，不用人工介入。
        if !current.username.is_empty() && !current.password.is_empty() {
            match crate::login::login_by_password(&current.username, &current.password) {
                Ok(mut renewed) => {
                    renewed.issued_at = agent2api_wasm_sdk::now();
                    remember_session(&renewed);
                    return Ok(renewed);
                }
                Err(error) => {
                    return Err(format!(
                        "SCNet 会话已失效，密码重登也失败：{error}（长效令牌：{}）",
                        if long_token_error.is_empty() { "未使用" } else { &long_token_error }
                    ));
                }
            }
        }

        Err(if long_token_error.is_empty() {
            "SCNet 会话已过期，且账号里没有长效令牌与密码；请重新登录".to_string()
        } else {
            format!("SCNet 会话续期失败：{long_token_error}；账号里没有密码可用于重登，请重新登录")
        })
    }

    /// 写回账号 secret（保留密码等其它键）。
    pub fn write_into(&self, secret: &mut Value) {
        if let Some(object) = secret.as_object_mut() {
            object.insert("cookie".to_string(), json!(self.cookie));
            object.insert("accessJwt".to_string(), json!(self.access_jwt));
            object.insert("refreshJwt".to_string(), json!(self.refresh_jwt));
            object.insert("longToken".to_string(), json!(self.long_token));
            object.insert("userId".to_string(), json!(self.user_id));
            object.insert("userName".to_string(), json!(self.user_name));
            object.insert("username".to_string(), json!(self.username));
            object.insert("password".to_string(), json!(self.password));
            object.insert("issuedAt".to_string(), json!(self.issued_at));
            object.insert(
                "expiresAt".to_string(),
                json!(self.issued_at + endpoints::LONG_TOKEN_TTL_MS),
            );
        }
    }

}

/// 会话缓存：账号作用域的单条状态，键固定，schema 1。
///
/// 存的是 refreshed 之后的 cookie / accessJwt / issuedAt；20 分钟窗口内
/// 直接复用，避免每次请求都去续期。
const CACHE_KEY: &str = "platform_session";
const CACHE_SCHEMA: u32 = 1;

fn cached_session() -> Option<Session> {
    let snapshot = agent2api_wasm_sdk::state::get(
        agent2api_wasm_sdk::state::Scope::Account,
        CACHE_KEY,
        CACHE_SCHEMA,
    )
    .ok()?;
    let session = Session::from_secret(&snapshot.value).ok()?;
    session.usable().then_some(session)
}

fn remember_session(session: &Session) {
    let mut value = agent2api_wasm_sdk::json!({});
    session.write_into(&mut value);
    if let Ok(snapshot) = agent2api_wasm_sdk::state::get(
        agent2api_wasm_sdk::state::Scope::Account,
        CACHE_KEY,
        CACHE_SCHEMA,
    ) {
        let _ = agent2api_wasm_sdk::state::compare_exchange(
            agent2api_wasm_sdk::state::Scope::Account,
            CACHE_KEY,
            CACHE_SCHEMA,
            snapshot.revision,
            value,
            0,
        );
    }
}
