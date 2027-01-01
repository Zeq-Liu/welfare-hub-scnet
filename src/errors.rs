use agent2api_wasm_sdk::{json, Value};

fn integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str().and_then(|raw| raw.trim().parse().ok()))
}

fn status_of(body: &Value) -> Option<u16> {
    ["status", "code"].iter()
        .filter_map(|key| integer(&body[*key]))
        .filter_map(|value| u16::try_from(value).ok())
        .find(|status| (400..600).contains(status))
}

/// 上游给的恢复时刻（毫秒）。两种写法都认：
/// resetAt / resetTime 直接是时间戳；retryAfterSecs 是「还有多少秒」。
fn reset_at(body: &Value) -> Option<i64> {
    for key in ["resetAt", "resetTime", "reset_at"] {
        if let Some(value) = integer(&body[key]) {
            if value > 0 {
                return Some(value);
            }
        }
    }
    if let Some(seconds) = ["retryAfterSecs", "retry_after_secs", "retryAfter"]
        .iter()
        .find_map(|key| integer(&body[*key]))
    {
        if seconds > 0 {
            return Some(agent2api_wasm_sdk::now() + seconds * 1000);
        }
    }
    if let Some(value) = body.get("error").and_then(|error| error.get("retryAfterSecs")).and_then(|v| v.as_i64()) {
        if value > 0 {
            return Some(agent2api_wasm_sdk::now() + value * 1000);
        }
    }
    None
}

/// 这个 HTTP 状态码算不算错误响应。
///
/// ── 为什么只认状态码 ────────────────────────────────────────
/// 网关调用它时只传 `{status, headers}`（`plugin_host/rpc.rs` 的
/// `is_error_response_async`），**没有 body**。原先这里读
/// `params["body"]["error"]` 恒为 `None`，等于凭空少了一条判据。
/// 200 但正文是失败话术的响应由 `classify` + 拒答标记那条链路处理，
/// 不归这里管。
pub fn is_error_response(status: u16) -> Value {
    json!(status >= 400)
}

pub fn classify(status: u16, body: &Value) -> Value {
    let raw = body.to_string();
    let lower = raw.to_ascii_lowercase();
    let message = ["message", "msg", "error", "description"].iter()
        .find_map(|key| body.get(*key).and_then(Value::as_str))
        .map(str::to_string).unwrap_or_default();
    let code = status_of(body).unwrap_or(status);
    if lower.contains("1015") || code == 401 {
        return json!({ "kind": "token_expired", "status": 401, "message": message });
    }
    if lower.contains("1016") || lower.contains("quota") || lower.contains("balance") {
        return json!({ "kind": "quota_limited", "status": 429, "message": message });
    }
    if code == 429 {
        // 协议只认 quota_limited / token_expired / content_blocked / fatal。
        // 429 归「限额/风控」：网关标记冷却并换账号。
        return json!({ "kind": "quota_limited", "status": 429,
            "message": if message.is_empty() { "SCNet 触发上游限流，请稍后重试或更换账号".to_string() } else { message },
            "reset_at": reset_at(body) });
    }
    json!({ "kind": "fatal", "status": status, "message": message })
}

pub fn refusal_markers() -> Value {
    json!({ "finishes": [], "markers": [] })
}
