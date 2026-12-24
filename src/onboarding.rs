//! 结算记忆：领完之后记住「什么时候结清的」。
//!
//! 为什么需要它：上游的活动列表会持续返回已领完的活动，插件每次都要逐个
//! 问 redeem-status。领完那一刻把结果记下来，之后界面直接显示
//! 「一次性福利已结清 · 结算于 X」，不必每次重新扫一遍，也不会出现
//! 「已领取」一闪而过又变回「可领取」的抖动。
//!
//! 落点用宿主的 account 作用域状态（state.get / state.compare_exchange），
//! 一个账号一份，键名 onboarding，schema 1。结构：
//!   { at: 结算时刻(ms), earned: 本轮领到几个, tasks: 任务快照, total: 总数 }

use agent2api_wasm_sdk::{state, Value};

use agent2api_wasm_sdk::state::Scope;

const KEY: &str = "onboarding";
const SCHEMA: u32 = 1;

/// 读台账；没有或结构不对就当没记过。
pub fn load() -> Option<Value> {
    let snapshot = state::get(Scope::Account, KEY, SCHEMA).ok()?;
    let value = snapshot.value;
    if value.is_object() { Some(value) } else { None }
}

/// 已结清时给出结算时刻（毫秒），没有台账或没结清返回 None。
pub fn settled_at() -> Option<i64> {
    let value = load()?;
    let earned = value.get("earned").and_then(|item| item.as_i64()).unwrap_or(0);
    let total = value.get("total").and_then(|item| item.as_i64()).unwrap_or(0);
    if total <= 0 || earned < total {
        return None;
    }
    value.get("at").and_then(|item| item.as_i64())
}

/// 记一次结算。只有全部领完才写：还有没领的就不该宣称「已结清」。
///
/// 失败不报错 —— 台账是锦上添花，写不进去不该让领取本身失败。
pub fn remember(earned: i64, total: i64, tasks: &Value) {
    if total <= 0 || earned < total {
        return;
    }
    let value = agent2api_wasm_sdk::json!({
        "at": agent2api_wasm_sdk::now(),
        "earned": earned,
        "total": total,
        "tasks": tasks.clone()
    });
    // 拿当前 revision 做一次 compare_exchange；并发下失败就放弃，
    // 下一轮查询会再写一次。
    let Ok(snapshot) = state::get(Scope::Account, KEY, SCHEMA) else {
        return;
    };
    let _ = state::compare_exchange(Scope::Account, KEY, SCHEMA, snapshot.revision, value, 0);
}
