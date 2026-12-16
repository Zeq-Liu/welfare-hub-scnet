//! 短信验证码登录：两步，发码 → 验码。
//!
//! ── 为什么要走宿主的 login.sms.v1 ────────────────────────────
//! 网关把「发码」和「验码」拆成两次 admin.action 调用，中间那段状态
//! （手机号、冷却、次数限制、人机验证）全在宿主手里，插件只负责：
//!   收到 phone → 打上游发码 → 回 {status:"sent", ticket, retryAfter..., expiresAfter...}
//!   收到 phone+code+ticket → 打上游验码 → 回账号记录
//! ticket 是不透明值：宿主原样存、原样回传，插件用它把第一步的会话
//! Cookie 带到第二步。所以这里 ticket 就是 {"cookie": "..."}。
//!
//! 这条通道必须在 wasm.json 里声明 login.sms.v1，否则网关直接 502。

use agent2api_wasm_sdk::{json, Error, Result, Value};

use crate::client;
use crate::login;

/// 发码：POST /ac/api/auth/sendDesktopClientPhoneCode.action
const SEND_CODE_ACTION: &str = "/ac/api/auth/sendDesktopClientPhoneCode.action";
/// 验码：POST /ac/api/auth/loginDesktopClientByPhoneCode.action
const VERIFY_CODE_ACTION: &str = "/ac/api/auth/loginDesktopClientByPhoneCode.action";

fn text(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| {
            value
                .get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
        })
        .unwrap_or("")
        .to_string()
}

/// 发码。成功回 sent 状态，ticket 里带会话 Cookie 供验码用。
pub fn send(payload: &Value) -> Result<Value> {
    let phone = text(payload, &["phone"]);
    if phone.is_empty() {
        return Err(Error::http(400, "请填写手机号"));
    }
    if !phone.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::http(400, "手机号只能是数字"));
    }
    let (_, cookie) = client::login_form(SEND_CODE_ACTION, &[("phoneNum", phone.as_str())])
        .map_err(|error| Error::http(error.status.unwrap_or(502), error.message))?;
    if cookie.is_empty() {
        return Err(Error::http(502, "SCNet 没有返回会话 Cookie，无法继续验证码校验"));
    }
    Ok(json!({
        "status": "sent",
        "ticket": { "cookie": cookie, "phone": phone },
        "retryAfterSeconds": 60,
        "expiresAfterSeconds": 300
    }))
}

/// 验码。成功回账号记录（identity / public / secret）。
pub fn verify(payload: &Value) -> Result<Value> {
    let code = text(payload, &["code"]);
    if code.is_empty() {
        return Err(Error::http(400, "请填写短信验证码"));
    }
    let cookie = payload
        .get("ticket")
        .and_then(|ticket| ticket.get("cookie"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if cookie.is_empty() {
        return Err(Error::http(400, "验证码会话已失效，请重新获取验证码"));
    }
    let (data, fresh) = client::login_form_with_cookie(
        VERIFY_CODE_ACTION,
        &[("messageCode", code.as_str())],
        &cookie,
    )
    .map_err(|error| Error::http(error.status.unwrap_or(502), error.message))?;
    let merged = if fresh.is_empty() { cookie } else { format!("{cookie}; {fresh}") };
    let session = login::parse_session(&data, &merged).map_err(|error| Error::http(502, error.message))?;
    let secret = login::secret_of(&session);
    Ok(json!({
        "identity": crate::account::identity(&secret)?,
        "public": crate::account::view(&secret),
        "secret": secret,
        "desktop": false
    }))
}
