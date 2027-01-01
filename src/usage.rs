//! 余额与用量明细：三段来源合起来才是完整的「我还有多少」。
//!
//!   ① 量包余量（POST /charge/account/llmapi/resource/list/statistics）
//!      —— 按资源包逐条列：总量 / 余量 / 用量 / 到期日
//!   ② 试用配额（GET /llm/api/console/model 的 userQuota / userQuotaRemaining）
//!      —— 每个模型的免费额度，只收 modelType = LLM 的条目
//!   ③ 账号与套餐（GET /user/users/cluster-user-detail）
//!
//! 只查①会出现「明明有额度却显示免费模型可用」：②那条才是免费模型额度的来源。

use agent2api_wasm_sdk::{account, json, Value};

use crate::client;
use crate::session::Session;

/// 上游把数字写成字符串（"150000000"），两条路径都要能吃。
fn num(value: Option<&Value>) -> f64 {
    value
        .and_then(|item| {
            item.as_str()
                .and_then(|text| text.trim().parse::<f64>().ok())
                .or_else(|| item.as_f64())
        })
        .unwrap_or(0.0)
}

fn text_of(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("")
        .to_string()
}

fn cn(value: f64) -> String {
    let trim = |v: f64| {
        let text = format!("{v:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    if value.abs() >= 1e8 {
        trim(value / 1e8) + "亿"
    } else if value.abs() >= 1e4 {
        trim(value / 1e4) + "万"
    } else {
        (value as i64).to_string()
    }
}

/// 取当前账号所属的集群账号 ID（只有 Leader 那条才是本人的）。
fn account_id(session: &Session) -> std::result::Result<String, String> {
    let raw = client::acx(
        session,
        "GET",
        "/user/customer/group/curuser-group-list?start=0&limit=9999",
        None,
    )
    .map_err(|error| error.message)?;
    let rows = raw.as_array().cloned().unwrap_or_default();
    rows.iter()
        .find(|row| row.get("isGroupLeader").and_then(Value::as_str) == Some("Leader"))
        .and_then(|row| row.get("accountId").and_then(Value::as_str))
        .map(str::to_string)
        .ok_or_else(|| "SCNet 账号没有可用的集群账号（会话可能已失效）".to_string())
}

/// ① 量包：逐条列明细，同时汇总。
fn packages(session: &Session, account_id: &str) -> std::result::Result<(Vec<Value>, f64, f64, String), String> {
    let mut credits = Vec::new();
    let payload = json!({ "accountId": account_id });
    let raw = client::acx(
        session,
        "POST",
        "/charge/account/llmapi/resource/list/statistics",
        Some(&payload),
    )
    .map_err(|error| error.message)?;
    // 上游 2026-12 改版：明细数组字段由 list 改为 records。
    let rows = raw
        .get("records")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut remain_total = 0.0_f64;
    let mut purchased_total = 0.0_f64;
    let mut latest_expire = String::new();
    for row in &rows {
        // 只统计生效中的桶；disable 的是已用完/已过期，不该出现在余量里。
        if text_of(row, &["status"]) != "enable" {
            continue;
        }
        // resourceId 就是模型名（实测 "GLM-5.3-Flash"）。
        // 按 resourceId → resource → resourceName → name 顺序取，
        // 上游加字段或换名都能兜住；实在没有才退到通用文案。
        let name = {
            let found = text_of(row, &["resourceId", "resource", "resourceName", "name"]);
            if found.is_empty() { "量包".to_string() } else { found }
        };
        let balance = num(row.get("balance"));
        let purchased = num(row.get("purchaseCount"));
        remain_total += balance;
        purchased_total += purchased;
        let expire = text_of(row, &["expireTime", "endTime"]);
        let expire = expire.get(..10).unwrap_or("").to_string();
        if !expire.is_empty() && (latest_expire.is_empty() || expire < latest_expire) {
            latest_expire = expire.clone();
        }
        // 界面只渲染 name / remain / grantReason：给了 total 就会画进度条，
        // 并显示成「剩 X / Y」。这里只留可用量。
        credits.push(json!({
            "name": name,
            "unit": "token",
            "remain": balance,
            "grantReason": if expire.is_empty() {
                "免费试用".to_string()
            } else {
                "免费试用 · ".to_string() + &expire + " 到期"
            }
        }));
    }
    // 上游另有 totalBalance（全量口径）；list 为空时才用它兜底，
    // 两口径不同源时以逐条累加为准，避免 used 算出负数。
    if purchased_total <= 0.0 {
        let total = num(raw.get("totalBalance"));
        if total > 0.0 {
            remain_total = total;
        }
    }
    Ok((credits, remain_total, purchased_total, latest_expire))
}

/// ② 试用配额：每个模型一条，来自模型目录的 userQuota 字段。
fn trial_quota(session: &Session) -> Vec<Value> {
    let mut wallets = Vec::new();
    let Ok(raw) = client::acx(session, "GET", "/llm/api/console/model", None) else {
        return wallets;
    };
    let rows = raw
        .as_array()
        .cloned()
        .or_else(|| {
            ["data", "records", "list", "models"]
                .iter()
                .find_map(|key| raw.get(*key).and_then(Value::as_array).cloned())
        })
        .unwrap_or_default();
    for row in &rows {
        // 只收 LLM：MiniMax-H3 那种 1 次视频试用混进来会显示成「1 token」。
        let kind = text_of(&row, &["modelType", "type"]);
        if !kind.is_empty() && kind != "LLM" {
            continue;
        }
        let total = num(row.get("userQuota"));
        let remain = num(row.get("userQuotaRemaining"));
        if total <= 0.0 {
            continue;
        }
        let name = {
            let found = text_of(&row, &["displayName", "modelName", "name", "id"]);
            if found.is_empty() { "试用额度".to_string() } else { found }
        };
        let percent = if total > 0.0 {
            (remain / total * 100.0).round().min(100.0)
        } else {
            0.0
        };
        wallets.push(json!({
            "type": "trial_quota",
            "displayName": name.clone() + " 试用额度",
            "balance": remain,
            "balanceView": cn(remain) + " / " + &cn(total),
            "total": total,
            "used": (total - remain).max(0.0),
            "remainingPercent": percent,
            "unit": "token",
            "planName": "免费模型额度"
        }));
    }
    wallets
}

/// 1 Credits = 1000 token（SCNet 官方兑换比例，5 万积分 = 5000 万 token）。
/// 界面统一按 token 展示，换算只在这一层做。
const TOKENS_PER_CREDIT: f64 = 1000.0;

/// 按候选键名取数字：上游同一语义的字段名换过好几次，全试一遍。
fn num_pick(value: &Value, keys: &[&str]) -> f64 {
    keys.iter().map(|key| num(value.get(*key))).find(|v| *v > 0.0).unwrap_or(0.0)
}

/// Token Plan 套餐的一行额度。
struct PlanRow {
    name: String,
    total: f64,
    used: f64,
    remain: f64,
    unit: String,
    expire: String,
}

/// ④ Token Plan 套餐额度（GET /charge/account/currentuser/tokenplan/list）。
///
/// 与量包不是一个池子：量包是按量付费充值进来的 token 包，
/// Token Plan 是订阅套餐的 Credits，两者互不抵扣。
/// 没买套餐时这个接口回 401 或空，静默跳过，不影响按量付费的显示。
fn token_plan_rows(session: &Session) -> Vec<PlanRow> {
    let Ok(raw) = client::acx(
        session,
        "GET",
        "/charge/account/currentuser/tokenplan/list",
        None,
    ) else {
        return Vec::new();
    };
    let rows = raw
        .as_array()
        .cloned()
        .or_else(|| {
            ["data", "records", "list"]
                .iter()
                .find_map(|key| raw.get(*key).and_then(Value::as_array).cloned())
        })
        .unwrap_or_default();

    let mut out = Vec::new();
    for row in &rows {
        // 实测字段（2026-11-29）：
        //   totalAmount / usedAmount / unit="CREDITS" / name / maxExpireTime
        let status = text_of(row, &["status"]);
        if !status.is_empty() && status != "enable" {
            continue;
        }
        let total = num_pick(
            row,
            &["totalAmount", "All", "planCredits", "monthlyCredits", "totalCredits"],
        );
        let used = num_pick(
            row,
            &["usedAmount", "used", "usedCredits", "consumeCredits", "consumedCredits", "consume", "usage"],
        );
        if total <= 0.0 {
            continue;
        }
        let remain = (total - used).max(0.0);
        let name = {
            let found = text_of(row, &["name", "planName", "packageName", "code"]);
            if found.is_empty() { "Token Plan".to_string() } else { found }
        };
        let unit = {
            let found = text_of(row, &["unit"]);
            if found.is_empty() { "CREDITS".to_string() } else { found }
        };
        let expire = text_of(row, &["maxExpireTime", "expireTime", "endTime", "expiredTime"]);
        out.push(PlanRow {
            name,
            total,
            used,
            remain,
            unit,
            expire: expire.get(..10).unwrap_or("").to_string(),
        });
    }
    out
}

/// ③ 账号与套餐信息。
fn account_detail(session: &Session) -> (String, String) {
    let Ok(rows) = client::acx(session, "GET", "/user/users/cluster-user-detail", None) else {
        return (String::new(), String::new());
    };
    let list = rows.as_array().cloned().unwrap_or_default();
    let Some(first) = list.first() else {
        return (String::new(), String::new());
    };
    let info = first.get("accountDetail").cloned().unwrap_or(json!({}));
    let name = text_of(&info, &["name", "accountName"]);
    let plan = text_of(&info, &["type", "accountType"]);
    (name, plan)
}

pub fn query() -> agent2api_wasm_sdk::Result<Value> {
    let record = account()?;
    let secret = record.get("secret").cloned().unwrap_or(Value::Null);
    let session = Session::ensure(&secret).map_err(agent2api_wasm_sdk::Error::new)?;

    let mut wallets: Vec<Value> = Vec::new();
    // 界面「积分明细」列表读的是 credits，不是 wallets —— 两个都要填，
    // 只填 wallets 的话明细里看不到任何条目。
    let mut credits: Vec<Value> = Vec::new();
    let mut available = 0.0_f64;

    {
        let id = account_id(&session).map_err(agent2api_wasm_sdk::Error::new)?;
        let (rows, remain, purchased, latest_expire) =
            packages(&session, &id).map_err(agent2api_wasm_sdk::Error::new)?;
        credits.extend(rows);
        available += remain;
        if purchased > 0.0 {
            wallets.push(json!({
                // 网关只认 token_plan / trial_quota 两种 type，别自造。
                // 不带 total / used：界面会据此画进度条，只要余额。
                "type": "token_plan",
                "displayName": "量包合计",
                "balance": remain,
                "balanceView": cn(remain) + " token",
                "unit": "token",
                "planName": if latest_expire.is_empty() {
                    "量包".to_string()
                } else {
                    "量包 · ".to_string() + &latest_expire + " 到期"
                }
            }));
        }
    }

    // Token Plan 套餐：上游给的是 Credits，这里统一换算成 token 展示。
    let plans = token_plan_rows(&session);
    let mut plan_tokens = 0.0_f64;
    for plan in &plans {
        let tokens = plan.remain * TOKENS_PER_CREDIT;
        plan_tokens += tokens;
        credits.push(json!({
            "name": plan.name,
            "unit": "token",
            "remain": tokens,
            "grantReason": if plan.expire.is_empty() {
                "Token Plan".to_string()
            } else {
                "Token Plan · ".to_string() + &plan.expire + " 到期"
            }
        }));
        wallets.push(json!({
            "type": "token_plan",
            "displayName": plan.name,
            "balance": tokens,
            "balanceView": cn(tokens) + " token",
            "unit": "token",
            "planName": if plan.expire.is_empty() {
                plan.name.clone()
            } else {
                plan.name.clone() + " · " + &plan.expire + " 到期"
            }
        }));
    }
    available += plan_tokens;

    // 试用额度单独成桶：它属于模型级免费额度，和量包不是一个池子。
    let trial = trial_quota(&session);
    let trial_remain: f64 = trial.iter().map(|item| num(item.get("balance"))).sum();
    available += trial_remain;
    wallets.extend(trial);

    let (plan_account, plan_type) = account_detail(&session);
    let user_name = secret
        .get("userName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let has_plan = !plans.is_empty();

    // 全部换算成 token 之后，折叠卡只报一个总数。
    // 耗尽时如实返回 0：宿主用 available 当余额读数，「余额不足处理」和限制器
    // 都按 remaining < 阈值 判定。这里兜底成非零值会让阈值永远判不到，
    // 账号不会停止，继续走上游的按量付费。
    let available = available.max(0.0);
    let available_view = format!("可用 {} token", cn(available));

    // 单位统一 token —— 套餐已按 1:1000 折算，不再混 CREDITS。
    let top_unit = "token";

    Ok(json!({
        "available": available,
        "availableView": available_view,
        "unit": top_unit,
        "wallets": wallets,
        "credits": credits,
        "subscription": {
            // 界面模板是「套餐 {planName}」，左边标签已经是「套餐」了，
            // 有 Token Plan 时值留空，避免「套餐 套餐」。
            "planName": if has_plan {
                String::new()
            } else if plan_type.is_empty() {
                "SCNet 量包".to_string()
            } else {
                plan_type
            },
            "status": Value::Null,
            "expireAt": Value::Null
        },
        "account": if plan_account.is_empty() { user_name } else { plan_account },
        "user": secret.get("userId").cloned().unwrap_or(Value::Null)
    }))
}
