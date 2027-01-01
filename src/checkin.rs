//! 每日签到：把「福利活动待领券」包成宿主的 checkin.claim。
//!
//! 上游没有独立的签到接口 —— SCNet 的「签到」就是桌面端登录后自动跑一遍
//! 活动领券。所以这里复用 claim 那条链路：拉启用中的活动、逐个
//! claim-and-redeem，按结果折成宿主的六档 outcome。
//!
//! ── 为什么插件自己不记「今天签过没有」──────────────────────────
//! 宿主按 outcome 落签到台账（checkin_claim 把 done 折成 alreadyCompleted），
//! 插件再存一份只会跟台账对不上。
//!
//! ── 为什么不用 claim::status 先查状态 ──────────────────────────
//! claim::status 会对每个活动单独打一次 redeem-status，二十个活动就是二十次
//! 往返，签到这种每天一次的批量操作没必要。直接拉列表再逐个 claim，靠上游
//! 的「已领取」报错判重，请求数少一半。

use agent2api_wasm_sdk::{json, Value};

use crate::{claim, client, session::Session};

/// 上游「已经领过」的报错特征。
///
/// 判重不能只看 HTTP 状态：这类业务失败在某些版本里也是 200 + 业务码。
fn already(message: &str) -> bool {
    // 不放进单独的 "claimed"：英文报错里出现它的场合太泛，
    // 会把真失败误判成「已领」。"already claimed" 已被 "already" 盖住。
    const MARKS: &[&str] = &[
        "已领取", "已参与", "重复", "MARKET030037", "already", "redeemed",
    ];
    let lower = message.to_lowercase();
    MARKS.iter().any(|mark| lower.contains(&mark.to_lowercase()))
}

/// 跑一次签到，返回明细（给 report 折算）。
pub fn run(session: &Session) -> Value {
    // ── 这两个过滤条件缺一不可 ────────────────────────────────────
    // 不带 activityType 会拉回全部活动：峰会互动、会员权益、机构介绍一类
    // 占 48 条，直接 claim 全部报错，签到就永远显示失败。
    // 实测（2026-12-15）：不带过滤 50 条，带过滤只剩 2 条客户端领取活动。
    let request = json!({
        "activityName": "",
        "activityType": "clientActivity",
        "createBy": "",
        "endTime": "",
        "page": 1,
        "size": 20,
        "startTime": "",
        "status": "enable",
        "timeType": "activityTime"
    });
    let raw = match client::acx(
        session,
        "POST",
        "/operation/market/activity/published/list",
        Some(&request),
    ) {
        Ok(value) => value,
        Err(error) => {
            return json!({
                "outcome": "failed",
                "message": "签到失败：拉不到活动列表 · ".to_string() + &error.message,
                "claimed": [],
                "skipped": [],
                "failed": []
            })
        }
    };

    let rows = raw
        .get("records")
        .and_then(Value::as_array)
        .or_else(|| raw.get("list").and_then(Value::as_array))
        .or_else(|| raw.get("data").and_then(Value::as_array))
        .or_else(|| raw.as_array())
        .cloned()
        .unwrap_or_default();

    let mut claimed: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();

    for row in &rows {
        // 上游若忽略过滤参数，这里再挡一次：非客户端领取类活动没有券，
        // 硬 claim 只会拿到「活动不存在」之类的报错。
        if let Some(kind) = row.get("activityType").and_then(Value::as_str) {
            if kind != "clientActivity" {
                continue;
            }
        }
        // 券接口认的是 marketActivityId，列表里 activityCode 可能是另一个值。
        let code = ["marketActivityId", "activityCode", "code", "activityId"]
            .iter()
            .find_map(|key| row.get(*key).and_then(Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("");
        if code.is_empty() {
            continue;
        }
        let title = ["activityName", "name", "title"]
            .iter()
            .find_map(|key| row.get(*key).and_then(Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(code)
            .to_string();

        let (_, ok, message) = claim::claim_one(session, code);
        if ok {
            claimed.push(title);
        } else if already(&message) {
            skipped.push(title);
        } else {
            failed.push(title + "：" + &message);
        }
    }

    let outcome = if !claimed.is_empty() {
        "claimed"
    } else if !failed.is_empty() {
        "failed"
    } else if rows.is_empty() {
        "inactive"
    } else {
        "done"
    };

    json!({
        "outcome": outcome,
        "claimed": claimed,
        "skipped": skipped,
        "failed": failed,
        "total": rows.len(),
    })
}

/// 明细 → 宿主 CheckinReport（outcome / credit / streak / message）。
pub fn report(result: &Value) -> Value {
    let joined = |key: &str| {
        result[key]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("、")
            })
            .unwrap_or_default()
    };
    let claimed = joined("claimed");
    let skipped = joined("skipped");
    let failed = joined("failed");
    let outcome = result.get("outcome").and_then(Value::as_str).unwrap_or("failed");

    // run() 带回来的具体原因优先：拉列表失败时它是唯一线索，
    // 重新拼一句「签到失败」会把排查信息全丢掉。
    let detail = result.get("message").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if !detail.is_empty() {
        return json!({
            "outcome": outcome,
            "message": detail,
            "credit": if claimed.is_empty() { Value::Null } else { json!(claimed) },
        });
    }

    let message = match outcome {
        "claimed" => "已领取：".to_string() + &claimed,
        "done" => {
            if skipped.is_empty() {
                "今天没有待领的活动".to_string()
            } else {
                "今日已领：".to_string() + &skipped
            }
        }
        "inactive" => "当前没有可领的活动".to_string(),
        _ => {
            if failed.is_empty() {
                "签到失败".to_string()
            } else {
                "领取失败：".to_string() + &failed
            }
        }
    };

    json!({
        "outcome": outcome,
        "message": message,
        "credit": if claimed.is_empty() { Value::Null } else { json!(claimed) },
    })
}

/// checkin.claim 的入口：跑一次签到并折算成宿主报告。
pub fn claim_now(session: &Session) -> Value {
    report(&run(session))
}
