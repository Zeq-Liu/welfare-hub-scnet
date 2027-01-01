//! 登录：长效令牌通道（desktopToken 换平台会话）。
//!
//! 网关对带 methodIndex 的方式一律先调 login.start；验证完成后把凭据编进
//! flow，由 login.poll 交账号。

use agent2api_wasm_sdk::{json, Error, Result, Value};

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// 密码登录的「两阶段」暂存：start 阶段登录成功后把完整会话（**含账号密码**）
/// 放到这里，poll 阶段凭一次性 token 取回。
///
/// ── 为什么不能把密码塞进 flow ──────────────────────────────
/// flow 是宿主保存的不透明串（上限 256 字符，见 wasm host 的校验），
/// 里面放密码等于明文；而长效令牌 + 密码又必然超长。
/// 放进程内存既避开长度限制，也不让密码离开插件地址空间。
///
/// 条目 15 分钟过期 —— 与宿主登录流程的存活时间一致，超时即视为放弃。
fn pending() -> &'static Mutex<HashMap<String, (Session, i64)>> {
    static PENDING: OnceLock<Mutex<HashMap<String, (Session, i64)>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(HashMap::new()))
}

fn sweep(entries: &mut HashMap<String, (Session, i64)>) {
    let now = agent2api_wasm_sdk::now();
    entries.retain(|_, (_, until)| *until > now);
}

/// 一次性 token：8 字节随机数的十六进制（宿主 random.bytes 回的是 base64）。
fn flow_token() -> std::result::Result<String, String> {
    use base64::Engine;
    let raw = agent2api_wasm_sdk::host("random.bytes", json!({ "length": 8 }))
        .map_err(|_| "宿主随机数不可用，无法生成登录标识".to_string())?
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| "宿主随机数格式无效".to_string())?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|_| "宿主随机数无法解码".to_string())?;
    if bytes.is_empty() {
        // 不能用时间戳兜底：flow 是登录流程的唯一凭证，而暂存里放着
        // 含账号密码的完整会话 —— 可预测的 flow 等于把密码交出去。
        return Err("宿主随机数为空，已中止登录".to_string());
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

use crate::client;
use crate::session::Session;

const TOKEN_ACTION: &str = "/ac/api/auth/loginDesktopClientByToken.action";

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

fn looks_like_desktop_token(value: &str) -> bool {
    !value.starts_with("sk-") && value.len() >= 16
}

pub(crate) fn parse_session(data: &Value, cookie: &str) -> Result<Session> {
    let access_jwt = text(data, &["X-Jwt-Access-Token", "accessJwt", "accessToken"]);
    if access_jwt.is_empty() {
        return Err(Error::http(502, "SCNet 登录响应缺少 accessJwt"));
    }
    if cookie.is_empty() {
        return Err(Error::http(502, "SCNet 登录响应缺少会话 Cookie"));
    }
    let long_token = ["token", "accessToken"]
        .iter()
        .find_map(|key| {
            data.get(*key)
                .and_then(Value::as_str)
                .filter(|item| !item.is_empty() && *item != access_jwt && looks_like_desktop_token(item))
                .map(str::to_string)
        })
        .unwrap_or_default();
    let user_id = data
        .get("id")
        .map(|value| match value {
            Value::String(item) => item.clone(),
            Value::Number(number) => number.to_string(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    Ok(Session {
        cookie: cookie.to_string(),
        access_jwt,
        refresh_jwt: text(data, &["X-Jwt-Refresh-Token"]),
        long_token,
        user_id,
        user_name: text(data, &["userName"]),
        issued_at: agent2api_wasm_sdk::now(),
        // 账号密码由 login_by_password 登录成功后再补进来（续期时要用）。
        username: String::new(),
        password: String::new(),
    })
}

pub(crate) fn login_by_token(token: &str) -> Result<Session> {
    let (data, cookie) = client::login_form(
        TOKEN_ACTION,
        &[("desktopToken", token), ("sensors_anon_id", "")],
    )?;
    let mut session = parse_session(&data, &cookie)?;
    session.long_token = token.to_string();
    Ok(session)
}

pub fn start(params: &Value) -> Result<Value> {
    let payload = &params["payload"];
    let token = text(payload, &["token", "desktopToken"]);
    if token.is_empty() {
        return Err(Error::http(
            400,
            "请填写 desktopToken：客户端 config.json 里的 accessToken，或登录接口返回的 token",
        ));
    }
    let session = login_by_token(&token)?;
    // ── 明文凭据不进 flow ─────────────────────────────────────
    // 网关把 start 返回的 `flow` 原样写进 /api/session/login/start 的响应体
    // （server/api/session.rs），desktopToken 会一路进前端内存、桌面壳 devtools
    // 和请求日志；而且宿主卡 `flow.len() <= 256`，JWT 形态的令牌很容易超长。
    // 所以会话留在插件进程内存，flow 只带一次性 token —— 与密码通道同一条路。
    let flow_token = flow_token().map_err(|error| Error::http(502, error))?;
    if let Ok(mut entries) = pending().lock() {
        sweep(&mut entries);
        entries.insert(flow_token.clone(), (session, agent2api_wasm_sdk::now() + 900_000));
    }
    Ok(json!({
        "flow": "pwd|".to_string() + &flow_token,
        "url": "",
        "instructions": "令牌已验证，正在添加账号",
        "poll_interval_ms": 0,
        "external_browser": false,
        "allowed_hosts": []
    }))
}

pub fn poll(params: &Value) -> Result<Value> {
    let flow = params.get("flow").and_then(Value::as_str).unwrap_or("").trim();

    // 密码登录：start 阶段已经登录成功，这里只把暂存的会话取回来。
    // 取不到（进程重启 / 超过 15 分钟）说明这次流程作废了，让用户重来。
    if let Some(token) = flow.strip_prefix("pwd|") {
        let restored = pending()
            .lock()
            .ok()
            .and_then(|mut entries| {
                sweep(&mut entries);
                entries.remove(token.trim()).map(|(session, _)| session)
            });
        let Some(session) = restored else {
            return Ok(json!({ "state": "failed", "message": "登录流程已超时，请重新输入账号密码" }));
        };
        let secret = secret_of(&session);
        return Ok(json!({
            "state": "done",
            "account": {
                "identity": format!("scnet-{}", session.user_id),
                "public": crate::account::view(&secret),
                "secret": secret,
                "desktop": false
            }
        }));
    }

    let token = flow.strip_prefix("token|").unwrap_or("").trim().to_string();
    if token.is_empty() {
        return Ok(json!({ "state": "failed", "message": "登录流程已失效，请重新填写令牌" }));
    }
    let session = login_by_token(&token)?;
    let secret = json!({
        "cookie": session.cookie,
        "accessJwt": session.access_jwt,
        "refreshJwt": session.refresh_jwt,
        "longToken": session.long_token,
        "userId": session.user_id,
        "userName": session.user_name,
        "issuedAt": session.issued_at,
        "expiresAt": session.issued_at + crate::endpoints::LONG_TOKEN_TTL_MS
    });
    Ok(json!({
        "state": "done",
        "account": {
            "identity": format!("scnet-{}", session.user_id),
            "public": crate::account::view(&secret),
            "secret": secret,
            "desktop": false
        }
    }))
}

/// 「添加账号」弹窗要的登录方式列表（admin.action + auth.methods）。
///
/// 三种方式，按易用度排序：
///   0 账号密码 —— 最省事，插件自己换会话（RSA 加密后提交）
///   1 手机验证码 —— 两步：发码、验码
///   2 desktopToken —— 从客户端 config.json 拿，兜底
///
/// 字段名一律 camelCase：网关按 rename_all = "camelCase" 反序列化，
/// 写错一个字段这条方式会被整条丢弃。
// ── 短信验证码方式（methodIndex 1）──────────────────────────
//
// SmsConfig 八个字段全部必填，而且网关会逐项校验范围：
//   phone_min 1..=32, phone_max >= phone_min
//   code_min 1..=16, code_max >= code_min
//   resend 1..=3600, expires 30..=900
// 少一个字段或超出范围，整份 auth.methods 会反序列化失败 —— 界面报
// 「插件返回的登录方式元数据无法解析」，连其他方式一起丢掉。

fn sms_method(index: u64) -> Value {
    json!({
        "methodIndex": index,
        "type": "sms",
        "label": "手机验证码",
        "instructions": "输入手机号获取验证码，再填入收到的短信码。",
        "prompts": [],
        "browserMode": "none",
        "localOnly": false,
        "manualCallback": false,
        "callbackInput": "url",
        "dynamicPrompts": false,
        "sms": {
            "phoneLabel": "手机号",
            "phonePlaceholder": "SCNet 绑定的手机号",
            "countryCodes": [{ "value": "86", "label": "中国大陆" }],
            "phoneMinLength": 6,
            "phoneMaxLength": 15,
            "codeMinLength": 4,
            "codeMaxLength": 8,
            "resendAfterSeconds": 60,
            "expiresAfterSeconds": 300
        }
    })
}

pub fn methods() -> Value {
    json!({
        "methods": [
            {
                "methodIndex": 0,
                "type": "api",
                "label": "账号密码",
                "instructions": "用 SCNet 用户名 / 手机号和密码登录，插件自动换模型 Key。",
                "prompts": [
                    {
                        "key": "username",
                        "type": "text",
                        "label": "用户名 / 手机号",
                        "placeholder": "SCNet 登录账号",
                        "optional": false,
                        "secret": false
                    },
                    {
                        "key": "password",
                        "type": "text",
                        "label": "密码",
                        "placeholder": "SCNet 登录密码",
                        "optional": false,
                        "secret": true
                    }
                ],
                "localOnly": false,
                "manualCallback": false,
                "callbackInput": "url",
                "dynamicPrompts": false
            },
            sms_method(1),
            {
                "methodIndex": 2,
                "type": "api",
                "label": "desktopToken",
                "instructions": "从客户端 config.json 里取 accessToken 填进来（最后兜底）。",
                "prompts": [
                    {
                        "key": "token",
                        "type": "text",
                        "label": "desktopToken",
                        "placeholder": "config.json 里的 accessToken",
                        "optional": false,
                        "secret": true
                    }
                ],
                "localOnly": false,
                "manualCallback": false,
                "callbackInput": "url",
                "dynamicPrompts": false
            }
        ]
    })
}

// ── 账号密码登录 ────────────────────────────────────────────
//
// 链路（与 magpie-scnet-auth 一致，来自客户端二进制）：
//   POST /ac/api/auth/loginDesktopClient.action
//     username + RSA(password) + encrypted=true + ph=1
//   → Set-Cookie: Token=…（平台会话）
//   → POST /acx/llm/api-key/createActivityApiKey（拿模型 Key）
//
// 先查 /ac/api/auth/isNeedCpatcha.action：该账号被要求图形验证码时，
// 密码通道走不通，如实报给用户让他改用 desktopToken。

const LOGIN_PASSWORD_ACTION: &str = "/ac/api/auth/loginDesktopClient.action";
const CAPTCHA_CHECK_ACTION: &str = "/ac/api/auth/isNeedCpatcha.action";

fn need_captcha() -> bool {
    match client::action_get(CAPTCHA_CHECK_ACTION) {
        Ok(data) => data.as_bool().unwrap_or(false),
        Err(_) => false,
    }
}

/// 账号密码登录：返回换好的平台会话。
pub fn login_by_password(username: &str, password: &str) -> std::result::Result<Session, String> {
    if need_captcha() {
        return Err(
            "该账号当前要求图形验证码，密码登录走不通。请先用 desktopToken 登录，\
             或在网页端登录一次后再试。"
                .to_string(),
        );
    }
    let encrypted = crate::crypto::encrypt(password)?;
    let (data, cookie) = client::login_form(
        LOGIN_PASSWORD_ACTION,
        &[
            ("username", username),
            ("password", encrypted.as_str()),
            ("captcha", ""),
            ("captchaKey", ""),
            ("encrypted", "true"),
            ("ph", "1"),
            // 要 7 天有效的长效令牌：不带这个参数，服务端只给短会话，
            // 20 分钟后所有平台面请求 401，且没有可续期的令牌。
            ("isSevenDaysValidity", "true"),
        ],
    )
    .map_err(|error| error.message)?;
    let mut session = parse_session(&data, &cookie).map_err(|error| error.message)?;
    // 账号密码就是「续期钥匙」：随 secret 加密落库，会话/令牌被作废时
    // 用它自动重登（见 Session::ensure 的二级续期）。
    session.username = username.trim().to_string();
    session.password = password.to_string();
    Ok(session)
}

// ── 账号密码与短信两条通道接入 start/poll ────────────────────

/// 按 methodIndex 分派的登录入口。
///
///   0 = 账号密码（插件自己换会话）
///   1 = desktopToken（粘贴客户端里的 accessToken）
/// 缺省走 1 —— 老调用方不带 methodIndex 时按令牌处理。
pub fn start_with_methods(params: &Value) -> Result<Value> {
    let payload = &params["payload"];
    let index = payload.get("methodIndex").and_then(Value::as_u64).unwrap_or(1);
    let inputs = payload.get("inputs").cloned().unwrap_or(Value::Null);
    match index {
        0 => {
            let username = text(&inputs, &["username"]);
            let password = text(&inputs, &["password"]);
            if username.is_empty() || password.is_empty() {
                return Err(Error::http(400, "请填写账号和密码"));
            }
            let session = login_by_password(&username, &password)
                .map_err(|error| Error::http(401, error))?;
            // 会话（含账号密码）暂存进程内存，flow 只带一次性 token：
            // 密码既不进 flow，也不落任何持久化位置（除账号 secret）。
            let token = flow_token().map_err(|error| Error::http(502, error))?;
            if let Ok(mut entries) = pending().lock() {
                sweep(&mut entries);
                entries.insert(token.clone(), (session, agent2api_wasm_sdk::now() + 900_000));
            }
            Ok(json!({
                "flow": "pwd|".to_string() + &token,
                "url": "",
                "instructions": "账号已验证，正在添加",
                "poll_interval_ms": 0,
                "external_browser": false,
                "allowed_hosts": []
            }))
        }
        _ => start(params),
    }
}

/// 把会话拼成账号 secret。
pub(crate) fn secret_of(session: &Session) -> Value {
    json!({
        "cookie": session.cookie,
        "accessJwt": session.access_jwt,
        "refreshJwt": session.refresh_jwt,
        "longToken": session.long_token,
        "userId": session.user_id,
        "userName": session.user_name,
        "issuedAt": session.issued_at,
        "expiresAt": session.issued_at + crate::endpoints::LONG_TOKEN_TTL_MS,
        "username": session.username,
        "password": session.password
    })
}
