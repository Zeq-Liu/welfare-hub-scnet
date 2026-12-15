//! SCNet 出网：平台面 /acx 请求与表单登录。
//!
//! 平台面每条请求都要四个头：Cookie、token（accessJwt）、source、version。
//! 缺 token 或 version 会被上游当成旧客户端拒掉。

use agent2api_wasm_sdk::{http, json, Error, Result, Value};

use crate::{endpoints, session::Session};

const CONTROL_TIMEOUT_MS: u64 = 20_000;
const UA: &str = "scnet-client/4.2.0";

/// form-urlencoded 的值编码（只处理会出现的字符，够用且不引第三方）。
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn form_body(form: &[(&str, &str)]) -> String {
    form.iter()
        .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn envelope(status: u16, body: &[u8]) -> Result<Value> {
    let text = String::from_utf8_lossy(body);
    if !(200..300).contains(&status) {
        // 只透传上游**明确给用户**的 message 字段，不拼整段响应体：
        // 上游 5xx / 网关错误页常回显请求头、内部 traceId、账号片段，
        // 整段拼进错误会一路进客户端可见文案。
        let detail = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|value| {
                ["msg", "message", "error_description"]
                    .iter()
                    .find_map(|key| value.get(*key).and_then(Value::as_str).map(str::to_string))
            })
            .filter(|text| !text.trim().is_empty() && text.chars().count() <= 200)
            .unwrap_or_else(|| "上游未给出可读原因".to_string());
        return Err(Error::http(status, format!("SCNet 平台返回 {status}：{detail}")));
    }
    let raw: Value = serde_json::from_str(&text)
        .map_err(|_| Error::new("SCNet 平台响应不是 JSON"))?;
    let code = raw.get("code").and_then(|value| match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    });
    match code {
        Some(0) | None => Ok(raw.get("data").cloned().unwrap_or(Value::Null)),
        Some(other) => Err(Error::new(format!("SCNet 平台错误 code={other}：{}",
            raw.get("msg").and_then(Value::as_str).unwrap_or("")
        ))),
    }
}

/// 平台面 /acx 调用。
pub fn acx(session: &Session, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
    // POST 必须带 Content-Type，否则上游按「没有请求体」处理，
    // 于是回 code=1003 params not enough —— 之前所有 POST 接口都栽在这里。
    let headers = if body.is_some() {
        json!({
            "Accept": "application/json",
            "Content-Type": "application/json",
            "Cookie": session.cookie,
            "token": session.access_jwt,
            "source": endpoints::SOURCE,
            "version": endpoints::CLIENT_VERSION,
            "User-Agent": UA
        })
    } else {
        json!({
            "Accept": "application/json",
            "Cookie": session.cookie,
            "token": session.access_jwt,
            "source": endpoints::SOURCE,
            "version": endpoints::CLIENT_VERSION,
            "User-Agent": UA
        })
    };
    let mut response = http::open_timeout(
        method,
        &endpoints::web(path),
        headers,
        body,
        CONTROL_TIMEOUT_MS,
    )?;
    let status = response.status;
    let bytes = response.bytes(8 * 1024 * 1024)?;
    envelope(status, &bytes)
}

/// 表单登录：返回（data, 拼好的 Cookie 串）。
pub fn login_form(path: &str, form: &[(&str, &str)]) -> Result<(Value, String)> {
    let headers = json!({
        "Accept": "application/json",
        "Content-Type": "application/x-www-form-urlencoded",
        "User-Agent": UA
    });
    let body = form_body(form);
    // 关键：表单必须走 open_raw 发原始字节。
    // open_timeout 会把 Value 再 JSON 序列化一次，String 体因此带上外层引号，
    // 上游拿到的是 "phoneNum=..." 这一整段（含引号），解析不出任何字段，
    // 表现就是 code=1003 params not enough: [phoneNum] is null。
    let mut response = http::open_raw_timeout(
        "POST",
        &endpoints::action(path),
        headers,
        Some(body.as_bytes()),
        CONTROL_TIMEOUT_MS,
    )?;
    let status = response.status;
    let cookie = response
        .header_values("set-cookie")
        .into_iter()
        .filter_map(|value| value.split(';').next())
        .map(str::trim)
        .filter(|value| value.contains('='))
        .collect::<Vec<_>>()
        .join("; ");
    let bytes = response.bytes(4 * 1024 * 1024)?;
    Ok((envelope(status, &bytes)?, cookie))
}

/// GET 一个 action 路径（不带 /acx 前缀），返回答复里的 data。
pub fn action_get(path: &str) -> Result<Value> {
    let headers = json!({
        "Accept": "application/json",
        "User-Agent": UA
    });
    let mut response = http::open_timeout(
        "GET",
        &endpoints::action(path),
        headers,
        None,
        CONTROL_TIMEOUT_MS,
    )?;
    let status = response.status;
    let bytes = response.bytes(1024 * 1024)?;
    envelope(status, &bytes)
}

/// 带 Cookie 的表单登录：短信验码要用第一步拿到的会话 Cookie。
pub fn login_form_with_cookie(
    path: &str,
    form: &[(&str, &str)],
    cookie: &str,
) -> Result<(Value, String)> {
    let headers = json!({
        "Accept": "application/json",
        "Content-Type": "application/x-www-form-urlencoded",
        "Cookie": cookie,
        "User-Agent": UA
    });
    let body = form_body(form);
    // 同 login_form：表单走原始字节，不能走 JSON 序列化。
    let mut response = http::open_raw_timeout(
        "POST",
        &endpoints::action(path),
        headers,
        Some(body.as_bytes()),
        CONTROL_TIMEOUT_MS,
    )?;
    let status = response.status;
    let fresh = response
        .header_values("set-cookie")
        .into_iter()
        .filter_map(|value| value.split(';').next())
        .map(str::trim)
        .filter(|value| value.contains('='))
        .collect::<Vec<_>>()
        .join("; ");
    let bytes = response.bytes(4 * 1024 * 1024)?;
    Ok((envelope(status, &bytes)?, fresh))
}
