//! 福利链路：列活动、查券批次、领券。
//!
//! 三个上游点，路径都是从旧实现（原生插件二进制里的字符串）核出来的：
//!   POST /operation/market/activity/published/list   —— 活动列表
//!   POST /market/coupon/redeem-status                —— 单个活动有没有可领批次
//!   POST /market/coupon/claim-and-redeem             —— 真领取（body 只有 activityCode）
//!
//! 「无领取入口」这个判定不能省：推广位（有内容、没券批次）只要混进待领列表，
//! 待领数就永远不为零，界面上的「可领取」会一直挂着，领完也不消失。

use agent2api_wasm_sdk::{json, Value};

use crate::client;
use crate::session::Session;

fn text_of(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .unwrap_or("")
        .to_string()
}

fn rows_of(raw: &Value) -> Vec<Value> {
    raw.get("records")
        .and_then(Value::as_array)
        .or_else(|| raw.get("list").and_then(Value::as_array))
        .or_else(|| raw.get("data").and_then(Value::as_array))
        .or_else(|| raw.as_array())
        .cloned()
        .unwrap_or_default()
}

/// 单个活动的领取状态。返回 (可领, 状态文案)。
///
/// claimed 判据与客户端一致：redeemTime 非空，或 status 等于 20。
///
/// ── 为什么返回 Result ──────────────────────────────────────
/// 请求失败（会话 401、网络、上游 5xx）**不能**当成「这个活动没有领取入口」：
/// 那会让所有活动被跳过 → `total=0` → 界面显示「一次性福利已结清」，
/// 而实际一个都没查。只有上游明确回 `data: null` / 非对象才是真没入口，
/// 其余失败一律向上抛，让调用方看见「查询失败」。
fn redeem_state(session: &Session, activity_code: &str) -> Result<(bool, String), String> {
    let request = json!({ "activityCode": activity_code });
    let data = client::acx(
        session,
        "POST",
        "/market/coupon/redeem-status",
        Some(&request),
    )
    .map_err(|error| error.message)?;
    if data.is_null() || !data.is_object() {
        return Ok((false, "无领取入口".to_string()));
    }
    let redeemed_at = text_of(&data, &["redeemTime"]);
    let status = data
        .get("status")
        .and_then(|item| {
            item.as_i64()
                .or_else(|| item.as_str().and_then(|text| text.trim().parse::<i64>().ok()))
        })
        .unwrap_or(0);
    if !redeemed_at.is_empty() || status == 20 {
        Ok((false, "已领取".to_string()))
    } else {
        Ok((true, "可领取".to_string()))
    }
}

/// 活动列表 + 每个活动的领取状态。
fn collect(session: &Session) -> Result<Vec<Value>, String> {
    let request = json!({ "page": 1, "size": 50 });
    let raw = client::acx(
        session,
        "POST",
        "/operation/market/activity/published/list",
        Some(&request),
    )
    .map_err(|error| error.message)?;
    let mut tasks = Vec::new();
    for row in rows_of(&raw) {
        let code = text_of(&row, &["activityCode", "code", "activityId"]);
        if code.is_empty() {
            continue;
        }
        let title = {
            let found = text_of(&row, &["activityName", "name", "title"]);
            if found.is_empty() { "福利活动".to_string() } else { found }
        };
        let subtitle = text_of(&row, &["plainActivityContent", "description", "remark"]);
        // 查询失败向上抛：不能让「查不到」变成「已结清」。
        let (claimable, state) = redeem_state(session, &code)?;
        // 纯推广位不进福利表：它没有券，列进来只会让待领数永远不为零。
        if state == "无领取入口" {
            continue;
        }
        tasks.push(json!({
            "id": "activity_".to_string() + &code,
            "activityCode": code,
            "title": title,
            "subtitle": subtitle,
            "state": state,
            "done": !claimable
        }));
    }
    Ok(tasks)
}

/// 查询：给网关的 claim.status。
pub fn status(session: &Session) -> Result<Value, String> {
    let tasks = collect(session)?;
    let total = tasks.len();
    let unclaimed = tasks
        .iter()
        .filter(|task| task.get("done").and_then(Value::as_bool) == Some(false))
        .count();
    Ok(json!({
        "tasks": tasks,
        "total": total,
        "unclaimed": unclaimed,
        "settled": total == 0 || unclaimed == 0
    }))
}

/// 领取一个活动。返回 (code, 成功, 文案)。
pub(crate) fn claim_one(session: &Session, activity_code: &str) -> (String, bool, String) {
    let request = json!({ "activityCode": activity_code });
    match client::acx(
        session,
        "POST",
        "/market/coupon/claim-and-redeem",
        Some(&request),
    ) {
        Ok(_) => (activity_code.to_string(), true, "领取成功".to_string()),
        Err(error) => (activity_code.to_string(), false, error.message),
    }
}

/// 领取：`claim_id` 为空 = 一键领全部可领的。
///
/// 已经领过的条目按幂等成功回报（claimed: true）——目标状态已达成，
/// 网关也正是靠 claimed: true 去落「福利已结清」的台账。回报 false 会让
/// 结算时间永远写不进去，界面上「已领取」一闪而过。
pub fn claim(session: &Session, claim_id: &str) -> Result<Value, String> {
    let trimmed = claim_id.trim();
    let code = trimmed.strip_prefix("activity_").unwrap_or(trimmed).to_string();
    if !code.is_empty() {
        let (activity_code, ok, message) = claim_one(session, &code);
        return Ok(json!({
            "claimed": ok,
            "activityCode": activity_code,
            "message": message
        }));
    }

    // 一键领取：先扫一遍，只对「可领取」的动手；已领的按成功回报。
    let tasks = collect(session)?;
    let mut results: Vec<Value> = Vec::new();
    let mut ok_count = 0;
    for task in &tasks {
        let activity_code = task
            .get("activityCode")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if activity_code.is_empty() {
            continue;
        }
        let done = task.get("done").and_then(Value::as_bool) == Some(true);
        if done {
            ok_count += 1;
            results.push(json!({
                "activityCode": activity_code,
                "name": task.get("title").cloned().unwrap_or(Value::Null),
                "claimed": true,
                "message": "早已领取"
            }));
            continue;
        }
        let (code_out, ok, message) = claim_one(session, &activity_code);
        if ok { ok_count += 1; }
        results.push(json!({
            "activityCode": code_out,
            "name": task.get("title").cloned().unwrap_or(Value::Null),
            "claimed": ok,
            "message": message
        }));
    }
    Ok(json!({
        "claimed": ok_count > 0,
        "count": ok_count,
        "tasks": results
    }))
}
