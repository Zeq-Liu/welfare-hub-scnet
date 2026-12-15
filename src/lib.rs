//! AI 福利社 · SCNet 超算互联网（WASM 插件）。
//!
//! 两套上游：平台面（登录 / 账户 / 密钥 / 活动）走 /acx，模型面是
//! OpenAI 兼容接口。用平台会话换一把模型 Key，再走模型面转发。

mod account;
mod chat;
mod claim;
mod checkin;
mod client;
mod crypto;
mod endpoints;
mod errors;
mod keys;
mod login;
mod metadata;
mod models;
mod onboarding;
mod session;
mod sms;
mod token;
mod usage;

use agent2api_wasm_sdk::{self as sdk, json, Error, Result, Value};

sdk::export_provider!(handle);

fn status(params: &Value) -> u16 {
    params["status"]
        .as_u64()
        .and_then(|status| u16::try_from(status).ok())
        .unwrap_or(502)
}

fn handle(method: &str, params: Value) -> Result<Value> {
    if params
        .get("provider")
        .is_some_and(|value| !value.is_null() && value != "" && value != endpoints::PROVIDER)
    {
        return Err(Error::coded("当前插件只处理 SCNet", "forbidden"));
    }
    match method {
        "init" => Ok(json!([metadata::info()])),
        "ping" => Ok(json!(true)),
        "provider.info" => Ok(metadata::info()),

        "account.normalize" => account::normalize(&params),
        "account.view" => account::show(&params),
        "account.identity" => account::identify(&params),

        "token.ensure" => token::ensure(&params),
        "token.refresh" => token::refresh(&params),
        "token.expiring" => Ok(token::expiring(&params)),

        "models.list" => models::list(&params),
        "models.refresh" => models::refresh(&params),
        "usage.query" => usage::query(),

        // 福利链路：查询是只读的，claim 才打上游写接口。
        "claim.status" => claim_status(),
        "claim" => claim_now(&params),

        // 每日签到：上游没有独立签到接口，等价于把活动券领一遍。
        // 宿主按 CheckinReport 四字段收：outcome / credit / streak / message。
        "checkin.claim" | "checkin" => {
            let session = session_now()?;
            Ok(checkin::claim_now(&session))
        }

        "conversation" => {
            chat::forward(params)?;
            Ok(Value::Null)
        }

        // 「添加账号」弹窗先问这个；不回就 501，界面显示「无法读取登录方式」。
        "admin.action" => match params["action"].as_str().unwrap_or("") {
            "auth.methods" => Ok(login::methods()),
            // 短信两步：发码与验码由网关经 admin.action 打进来，
            // 中间状态（手机号、冷却、次数）在宿主手里，插件只管上游往返。
            "login.sms.send" => sms::send(&params["payload"]),
            "login.sms.verify" => sms::verify(&params["payload"]),
            _ => Err(Error::unsupported()),
        },

        "login.start" => login::start_with_methods(&params),
        "login.poll" => login::poll(&params),
        "login.cancel" => Ok(json!({ "canceled": true })),
        "login.callback" => Err(Error::http(
            400,
            "SCNet 使用令牌或手机验证码登录，不接受授权码回调",
        )),

        "classify" => Ok(errors::classify(status(&params), &params["body"])),
        "is_error_response" => Ok(errors::is_error_response(status(&params))),
        "refusal_markers" => Ok(errors::refusal_markers()),
        "error.policy" => Ok(json!({ "stop": false })),
        "retry.decision" => Ok(json!({ "action": "default" })),
        "retry_advice" => Ok(Value::Null),
        "cooldown_models" => Ok(json!({ "models": [] })),
        "reasoning_patch" => Ok(json!({ "skip": "SCNet 不声明思考档位" })),

        _ => Err(Error::unsupported()),
    }
}

/// 取一个平台会话。
///
/// 必须走 `ensure` 而不是 `from_secret`：账号 secret 里存的是登录那一刻的
/// cookie / accessJwt，平台会话只有 20 分钟。`from_secret` 不做续期，
/// 十几分钟后再用就是 401「用户未登录!」—— 福利、领取、签到三条链路全栽在
/// 这里。`chat` / `models` 早就用的 `ensure`，所以那两处一直正常。
fn session_now() -> Result<session::Session> {
    let record = agent2api_wasm_sdk::account()?;
    let secret = record.get("secret").cloned().unwrap_or(Value::Null);
    session::Session::ensure(&secret).map_err(Error::new)
}

/// 福利状态：任务表 + 汇总 + 结算时刻。
fn claim_status() -> Result<Value> {
    let session = session_now()?;
    let mut result = claim::status(&session).map_err(Error::new)?;
    if let Some(at) = onboarding::settled_at() {
        result["settledAt"] = json!(at);
    }
    Ok(result)
}

/// 领取。claim_id 为空 = 一键领取。
fn claim_now(params: &Value) -> Result<Value> {
    let session = session_now()?;
    let claim_id = params
        .get("claim")
        .or_else(|| params.get("claimId"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let result = claim::claim(&session, claim_id).map_err(Error::new)?;
    // 领完把结果记进台账；没领完不记，界面才不会误报「已结清」。
    if let Ok(status) = claim::status(&session) {
        let total = status.get("total").and_then(Value::as_i64).unwrap_or(0);
        let unclaimed = status.get("unclaimed").and_then(Value::as_i64).unwrap_or(0);
        let tasks = status.get("tasks").cloned().unwrap_or(json!([]));
        onboarding::remember(total - unclaimed, total, &tasks);
    }
    Ok(result)
}
