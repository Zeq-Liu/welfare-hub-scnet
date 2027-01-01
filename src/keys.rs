//! 模型侧凭据：用平台会话换一把 OpenAI 兼容的 API Key。
//!
//! 链路与官方客户端一致：先试活动 Key（一次拿到 apiKey + baseUrl），
//! 拿到即用；失败再走集群账号 → 开通模型服务 → 查已有 Key → 新建。

use agent2api_wasm_sdk::{json, Value};

use crate::client;
use crate::endpoints;
use crate::session::Session;

pub struct Credential {
    pub api_key: String,
    pub base_url: String,
    /// Token Plan 专属 Key（`sk-tp-` 开头）。两套 Key 不通用：
    /// Token Plan Key 调普通模型回 403 "does not support Token Plan"，
    /// 按量付费 Key 抵扣不了套餐 Credits。调用方据此选 Key。
    pub token_plan: bool,
}

fn extract_key(raw: &Value) -> String {
    if let Some(text) = raw.as_str() {
        return text.trim().to_string();
    }
    for key in ["apiKey", "apikey", "key", "secret", "token"] {
        if let Some(text) = raw.get(key).and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return text.trim().to_string();
            }
        }
    }
    match raw.get("data") {
        Some(nested) => extract_key(nested),
        None => String::new(),
    }
}

fn str_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .map(|item| match item {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            other => other.to_string(),
        })
        .unwrap_or_default()
}

/// 活动 Key 返回的 baseUrl 形如 https://api.scnet.cn/api/llm，推理在 /v1 下。
fn inference_base(base: &str) -> String {
    let trimmed = base.trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1")
    }
}

fn from_activity(raw: &Value) -> Option<Credential> {
    let api_key = extract_key(raw);
    if api_key.is_empty() {
        return None;
    }
    let base = raw
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(endpoints::API_ORIGIN);
    Some(Credential {
        api_key,
        base_url: inference_base(base),
        token_plan: false,
    })
}

fn cluster_account_id(session: &Session) -> Result<String, String> {
    let raw = client::acx(session, "GET", "/user/users/cluster-user-detail", None)
        .map_err(|error| error.message)?;
    let rows = raw.as_array().cloned().unwrap_or_default();
    for row in rows {
        let id = str_field(&row, "accountId");
        if !id.is_empty() {
            return Ok(id);
        }
        if let Some(info) = row.get("accountDetail") {
            let id = str_field(info, "id");
            if !id.is_empty() {
                return Ok(id);
            }
        }
    }
    Err("SCNet 账号没有可用的集群账号".to_string())
}

fn ensure_service(session: &Session, account_id: &str) -> Result<(), String> {
    let path = format!("/llm/account/config/status?accountId={account_id}");
    let status = client::acx(session, "GET", &path, None).map_err(|error| error.message)?;
    let enabled = status
        .get("modelServiceEnabled")
        .map(|value| match value {
            Value::String(text) => text == "1",
            Value::Number(number) => number.as_i64() == Some(1),
            Value::Bool(flag) => *flag,
            _ => false,
        })
        .unwrap_or(false);
    if enabled {
        return Ok(());
    }
    let authorize = format!("/llm/account/config/authorize?accountId={account_id}");
    client::acx(session, "POST", &authorize, None)
        .map(|_| ())
        .map_err(|error| error.message)
}

/// 查已有 Key（取第一条的 apiKey）。
fn existing_key(session: &Session, account_id: &str) -> Result<Option<Credential>, String> {
    let payload = json!({
        "accountId": account_id,
        "serviceType": "model",
        "page": 1,
        "size": 20
    });
    let raw = client::acx(session, "POST", "/llm/api-key/query", Some(&payload))
        .map_err(|error| error.message)?;
    let rows = raw
        .get("records")
        .and_then(Value::as_array)
        .or_else(|| raw.get("data").and_then(Value::as_array))
        .cloned()
        .unwrap_or_default();
    for row in rows {
        let api_key = extract_key(&row);
        if api_key.is_empty() {
            continue;
        }
        let base = row
            .get("baseUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(endpoints::API_ORIGIN);
        return Ok(Some(Credential {
            api_key,
            base_url: inference_base(base),
            token_plan: false,
        }));
    }
    Ok(None)
}

/// Token Plan 套餐：Key + 推理基址 + 套餐模型清单，一次查询全部拿到。
///
/// 实测 `GET /acx/llm/api-key/token-plan/query`（2026-11-29）返回：
/// ```json
/// { "apiKey": "sk-tp-…",
///   "openAiBaseUrl": "https://api.scnet.cn/api/llm/v1",
///   "anthropicBaseUrl": "…",
///   "models": ["DeepSeek-V4.1-Flash-1017-Event"] }
/// ```
///
/// 与按量付费 Key 是两套体系：Token Plan Key 调普通模型回
/// `403 The current model does not support Token Plan`，
/// 按量付费 Key 抵扣不了套餐 Credits。所以只能按模型挑 Key。
pub struct TokenPlan {
    pub credential: Credential,
    pub models: Vec<String>,
}

pub fn token_plan(session: &Session) -> Option<TokenPlan> {
    let raw = client::acx(session, "GET", "/llm/api-key/token-plan/query", None).ok()?;
    let api_key = extract_key(&raw);
    if api_key.is_empty() {
        return None;
    }
    // 上游给了完整基址就直接用，没给才回落默认。
    let base_url = raw
        .get("openAiBaseUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(inference_base)
        .unwrap_or_else(|| inference_base(endpoints::API_ORIGIN));
    let models = raw
        .get("models")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Some(TokenPlan {
        credential: Credential { api_key, base_url, token_plan: true },
        models,
    })
}

/// 按模型挑 Key：`-Event` 后缀是 Token Plan 套餐模型，只能配 `sk-tp-` Key；
/// 其余走按量付费链路。
pub fn ensure_for(session: &Session, secret: &Value, model: &str) -> Result<Credential, String> {
    if model.to_ascii_lowercase().contains("-event") {
        return match token_plan(session) {
            Some(plan) => Ok(plan.credential),
            None => Err(format!(
                "模型 {model} 属于 Token Plan 套餐，但账号没有 Token Plan Key：请在 SCNet 控制台的 Token Plan 页面确认套餐已开通"
            )),
        };
    }
    ensure(session, secret)
}

/// 模型 Key 的持久缓存。
///
/// ── 为什么必须缓存 ──────────────────────────────────────────
/// 拿 Key 的兜底链路是「活动 Key → 集群账号 → 开通模型服务 → 查已有 Key」，
/// 4-5 次上游往返，其中 `createActivityApiKey` 是**写操作**（每次新建一把
/// 活动 Key）。不缓存的话每条对话都跑一遍，上游会堆出一大堆活动 Key。
///
/// 宿主只给 `account.get`（只读），账号 secret 写不回去，所以缓存落在
/// 插件状态（Account 作用域，与 `session.rs` 的会话缓存同一条通道）。
const CACHE_KEY: &str = "model_api_key";
const CACHE_SCHEMA: u32 = 1;

fn cached_credential() -> Option<Credential> {
    let snapshot = agent2api_wasm_sdk::state::get(
        agent2api_wasm_sdk::state::Scope::Account,
        CACHE_KEY,
        CACHE_SCHEMA,
    )
    .ok()?;
    let value = &snapshot.value;
    let api_key = value.get("apiKey").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if api_key.is_empty() {
        return None;
    }
    let at = value.get("apiKeyAt").and_then(Value::as_i64).unwrap_or(0);
    if agent2api_wasm_sdk::now() - at >= endpoints::KEY_CACHE_MS {
        return None;
    }
    Some(Credential {
        api_key,
        base_url: value
            .get("apiKeyBase")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| inference_base(endpoints::API_ORIGIN)),
        token_plan: value.get("tokenPlan").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn remember_credential(credential: &Credential) {
    let value = json!({
        "apiKey": credential.api_key,
        "apiKeyBase": credential.base_url,
        "tokenPlan": credential.token_plan,
        "apiKeyAt": agent2api_wasm_sdk::now(),
    });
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

/// 丢掉缓存的模型 Key。
///
/// 上游 401/403 时调用：Key 被吊销后如果继续用满 1 小时 TTL，用户会看到
/// 一串本可以避免的失败。清掉之后下一次 `ensure` 重新换一把。
pub fn forget() {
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
            json!({}),
            0,
        );
    }
}

/// 拿一把能用的模型 Key：插件状态缓存 → 账号 secret 缓存 → 活动 Key → 集群账号 → 已有 Key。
pub fn ensure(session: &Session, secret: &Value) -> Result<Credential, String> {
    if let Some(credential) = cached_credential() {
        return Ok(credential);
    }
    let cached_at = secret.get("apiKeyAt").and_then(Value::as_i64).unwrap_or(0);
    let cached_key = secret
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let cached_base = secret
        .get("apiKeyBase")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !cached_key.is_empty()
        && agent2api_wasm_sdk::now() - cached_at < endpoints::KEY_CACHE_MS
    {
        return Ok(Credential {
            api_key: cached_key,
            base_url: if cached_base.is_empty() {
                inference_base(endpoints::API_ORIGIN)
            } else {
                cached_base
            },
            token_plan: secret
                .get("apiKeyTokenPlan")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }

    if let Ok(raw) = client::acx(session, "POST", "/llm/api-key/createActivityApiKey", Some(&json!({}))) {
        if let Some(credential) = from_activity(&raw) {
            remember_credential(&credential);
            return Ok(credential);
        }
    }

    let account_id = cluster_account_id(session)?;
    ensure_service(session, &account_id)?;
    if let Some(credential) = existing_key(session, &account_id)? {
        remember_credential(&credential);
        return Ok(credential);
    }
    Err("SCNet 没有可用的模型 Key：请在控制台开通模型服务后重试".to_string())
}
