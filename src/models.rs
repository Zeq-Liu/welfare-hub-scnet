//! 模型目录：/acx/llm/api/console/model 拉取，失败回落静态清单。

use agent2api_wasm_sdk::{account, catalog, json, Result, Value};

use crate::client;
use crate::session::Session;

const FALLBACK: &[(&str, i64)] = &[
    ("DeepSeek-V4-Pro", 1_000_000),
    ("DeepSeek-V4.1-Flash", 1_000_000),
    ("GLM-5.3", 1_000_000),
    ("GLM-5.3-Flash", 1_000_000),
    ("Kimi-K3", 1_000_000),
    ("MiniMax-M3", 1_000_000),
    ("Qwen3.8-Flash", 1_000_000),
];

fn entry(id: &str, context: i64) -> Value {
    json!({
        "id": id,
        "name": id,
        "displayName": id,
        "contextWindow": context,
        "maxInputTokens": context,
        "maxOutputTokens": 32_768,
        "input": ["text"],
        "supportsImages": false,
        "supportsReasoning": true,
        "supportsToolCall": true
    })
}

pub fn fallback() -> Vec<Value> {
    FALLBACK.iter().map(|(id, ctx)| entry(id, *ctx)).collect()
}
/// 上游倍率 → 界面倍率列要的文本。
///
/// 两种上游形态都认：
///   - 纯数字（0.12 / "0.12"）→ "0.12x"
///   - 已经带 x 的展示串（"0.7x"）→ 原样保留
///
/// 容错：0 或负数视为「上游没给」，不写这个键（否则界面显示 0，
/// 容易被当成免费）；大于 100 的多半不是倍率，也不写。
fn ratio_text(value: &Value) -> String {
    let raw = match value {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        _ => return String::new(),
    };
    if raw.is_empty() {
        return String::new();
    }
    // 已经是 "0.7x" 这种展示串：只规范化小写 x，其余原样。
    let body = raw.trim_end_matches('x').trim_end_matches('X').trim();
    let already_x = body.len() != raw.len();
    let Ok(number) = body.parse::<f64>() else {
        return String::new();
    };
    if !(number > 0.0) || number > 100.0 {
        return String::new();
    }
    let text = format!("{number:.4}");
    let text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    if already_x {
        text + "x"
    } else {
        text + "x"
    }
}

fn parse(raw: &Value) -> Vec<Value> {
    let rows = raw
        .as_array()
        .cloned()
        .or_else(|| raw.get("data").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    let mut out = Vec::new();
    for row in rows {
        let model_type = row.get("modelType").and_then(Value::as_str).unwrap_or("");
        if !model_type.eq_ignore_ascii_case("LLM") {
            continue;
        }
        if row.get("disabled").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let id = row
            .get("modelName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if id.is_empty() {
            continue;
        }
        let context = row
            .get("maxToken")
            .and_then(Value::as_i64)
            .filter(|value| *value > 0)
            .map(|kib| kib.saturating_mul(1024))
            .unwrap_or(1_000_000);
        let images = row
            .get("modalities")
            .and_then(|value| value.get("input"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|value| value.eq_ignore_ascii_case("IMAGE"))
            })
            .unwrap_or(false);
        let mut item = entry(&id, context);
        item["supportsImages"] = json!(images);
        item["input"] = if images {
            json!(["text", "image"])
        } else {
            json!(["text"])
        };
        if let Some(name) = row.get("displayName").and_then(Value::as_str) {
            if !name.trim().is_empty() {
                item["displayName"] = json!(name.trim());
                item["name"] = json!(name.trim());
            }
        }
        // 倍率列（credits）：SCNet 没有这个字段。
        //
        // 实测（2026-11-24，直连 /acx/llm/api/console/model）：
        //   priceLabel      取值是 "none" / "free"，是价格标签不是倍率；
        //   modelBaseRate / userBaseRate  是内部计费基数，两者相除得到的
        //                   0.04 / 0.1 既没有任何上游文档支持，旧插件也从未
        //                   用过这两个字段（旧二进制里只出现 priceLabel）。
        // 所以这里不做除法推导：宁可不显示（界面是 —），也不编一个数。
        // priceLabel 只在它本身就是「数字」或「数字x」时才当倍率用。
        let label = row
            .get("priceLabel")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let ratio = ratio_text(&json!(label));
        if !ratio.is_empty() {
            item["credits"] = json!(ratio);
        }
        out.push(item);
    }
    out
}

fn remote() -> Result<Vec<Value>> {
    let record = account()?;
    let secret = record.get("secret").cloned().unwrap_or(Value::Null);
    let session = Session::ensure(&secret).map_err(agent2api_wasm_sdk::Error::new)?;
    let raw = client::acx(&session, "GET", "/llm/api/console/model", None)?;
    let mut models = parse(&raw);
    // Token Plan 套餐模型（`-Event` 后缀）不在通用目录里，单独并进来，
    // 否则界面选不到、一调就是 403。清单来自
    // `GET /acx/llm/api-key/token-plan/query` 的 `models` 字段，
    // 上游给什么就是什么，不按后缀猜。
    if let Some(plan) = crate::keys::token_plan(&session) {
        for id in plan.models {
            let exists = models
                .iter()
                .any(|row| row.get("id").and_then(Value::as_str) == Some(id.as_str()));
            if !exists {
                models.push(entry(&id, 1_000_000));
            }
        }
    }
    Ok(models)
}

/// 目录查询。
///
/// 必须按 ModelList { models, meta: { remote, refreshed_at } } 的结构回：
/// 只回 { models, remote } 会被网关当成畸形记录整份丢弃，界面表现就是
/// 「模型获取不了」。兜底清单同样要带 meta，否则连兜底都读不进去。
pub fn list(_params: &Value) -> Result<Value> {
    match remote() {
        Ok(models) if !models.is_empty() => Ok(catalog::refreshed(models)),
        _ => {
            // 上游失败：**优先回上次成功的目录**，别用静态兜底盖住真实清单。
            // 兜底只有 7 条，拿它顶上去会让界面显示「模型可用」，实际一调就 401。
            if let Ok(snapshot) = catalog::cached() {
                let has_models = snapshot
                    .get("models")
                    .and_then(Value::as_array)
                    .is_some_and(|models| !models.is_empty());
                if has_models {
                    return Ok(snapshot);
                }
            }
            Ok(json!({
                "models": fallback(),
                "meta": { "remote": false, "refreshed_at": 0 }
            }))
        }
    }
}

/// 主动刷新：失败要回 message，网关据此保留旧清单并告知用户。
pub fn refresh(_params: &Value) -> Result<Value> {
    let models = match remote() {
        Ok(models) => models,
        Err(error) => return Ok(catalog::failed(&error.message)),
    };
    if models.is_empty() {
        return Ok(catalog::failed("SCNet 模型目录为空，已保留原清单"));
    }
    Ok(catalog::refreshed(models))
}
