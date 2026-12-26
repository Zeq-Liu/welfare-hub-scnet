//! 对话转发：先确保拿到模型 Key，再用 OpenAI 兼容接口原样透传。

use agent2api_wasm_sdk::{
    account, http, json, stream_bytes, stream_head, take_body, Error, Result, Value,
};

use crate::keys;
use crate::session::Session;

pub fn forward(mut params: Value) -> Result<()> {
    let record = account()?;
    let secret = record.get("secret").cloned().unwrap_or(Value::Null);
    let session = Session::ensure(&secret).map_err(Error::new)?;

    let mut body = take_body(&mut params).unwrap_or(Value::Null);
    drop(params);
    if !body.is_object() {
        return Err(Error::http(400, "请求体必须是 JSON 对象"));
    }
    body["stream"] = json!(true);
    if body.get("stream_options").is_none_or(Value::is_null) {
        body["stream_options"] = json!({ "include_usage": true });
    }

    // Token Plan 的 Event 模型只能配 sk-tp- Key，按量付费 Key 会 403。
    let model_name = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let credential = keys::ensure_for(&session, &secret, &model_name).map_err(Error::new)?;

    let url = format!("{}/chat/completions", credential.base_url);
    let headers = json!({
        "Authorization": format!("Bearer {}", credential.api_key),
        "Content-Type": "application/json",
        "Accept": "text/event-stream"
    });
    // 对话超时交给宿主，插件不写死上限（流式长回答靠数据持续到达）。
    let mut response = http::open("POST", &url, headers, Some(&body))?;
    let status = response.status;
    if status >= 400 {
        let bytes = response.bytes(1024 * 1024).unwrap_or_default();
        // 只透传上游明确给用户的 message 字段，不拼整段响应体 ——
        // 上游错误页会回显请求头（含 Authorization）和内部 traceId。
        let detail = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| {
                ["message", "msg", "error_description", "detail"]
                    .iter()
                    .find_map(|key| value.get(*key).and_then(Value::as_str).map(str::to_string))
            })
            .filter(|text| !text.trim().is_empty() && text.chars().count() <= 200)
            .unwrap_or_else(|| "上游未给出可读原因".to_string());
        // Key 被吊销时立刻丢掉缓存：继续用到 TTL 结束会白失败一小时。
        if status == 401 || status == 403 {
            crate::keys::forget();
        }
        return Err(Error::http(status, format!("SCNet 上游返回 {status}：{detail}")));
    }
    stream_head(status)?;
    while let Some(bytes) = response.read()? {
        stream_bytes(&bytes)?;
    }
    Ok(())
}
