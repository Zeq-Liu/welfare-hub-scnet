//! provider 元数据。

use agent2api_wasm_sdk::{error_rules, json, Value};

use crate::endpoints;
use crate::models;

pub fn info() -> Value {
    let meta = json!({
        "id": endpoints::PROVIDER,
        "label": endpoints::LABEL,
        "order": endpoints::ORDER,
        "capabilities": {
            "chat": true,
            "stateful": false,
            // 见 token::expiring 的注释：宿主写不回账号 secret，声明 true 会让
            // 网关的 refresh_checked 必然 502。续期由 Session::ensure 内联完成。
            "refresh": false,
            "model_refresh": true,
            "usage": true,
            // 上游的「签到」就是活动领券，checkin.claim 走这条链路。
            "checkin": true,
            "claims": true,
            "web_login": true,
            "sse_model_rewrite": false,
            "sse_strip_newline_chunks": false,
            "anonymous_default_session": false,
            "system_proxy_when_unset": false,
            "refresh_uses_account": false,
            "supports_default_model": false,
            "env_credentials": false
        },
        "login_methods": [{
            "kind": "token",
            "label": "desktopToken",
            "placeholder": "客户端 config.json 里的 accessToken",
            "extra_fields": []
        }],
        "account_features": {
            "usage": true,
            "credit_detail": true,
            "credit_expiry": true,
            "identifier": ["userId", "userName"],
            "expiry": [],
            "long_lived": true
        },
        "default_models": models::fallback(),
        // ── 拒答标记（握手字段，网关从 provider.info 取一次）─────────────
        // `finish_reason` 命中：内容策略拒绝，不罚账号、换家。
        // SCNet 目前没观测到这种收尾，留空。
        "refusal_finishes": [],
        // 正文标记：**配额耗尽**型（命中要罚账号 + 冷却到窗口重置）。
        "refusal_markers": []
    });

    // 声明错误分类与处理规则，供网关的「提供商处理规则」列表读取。
    // 平台面业务码：1015 会话失效、1016 额度不足；模型面按 HTTP 状态。
    let classes = vec![
        error_rules::class("auth", &[401], &["1015"]),
        error_rules::class("quota", &[402, 429], &["1016", "Insufficient Balance"]),
    ];

    let rules = vec![
        error_rules::rule(
            "scnet_session",
            "SCNet 会话失效（1015）",
            "平台会话过期时报 1015；插件有长效令牌会自动续期一次，仍失败则冷却账号并换号。",
            "auth",
            &[401],
            "1015",
            "refresh_then_switch",
            "fixed",
            300,
            true,
            3600,
            "account",
        ),
        error_rules::rule(
            "scnet_quota",
            "SCNet 额度不足（1016）",
            "量包或试用额度不足时报 1016 / 402；冷却当前账号并切换到其他可用账号。",
            "quota",
            &[402, 429],
            "1016",
            "switch_account",
            "upstream",
            600,
            true,
            3600,
            "account",
        ),
        error_rules::rule(
            "scnet_rate",
            "SCNet 请求限流（429）",
            "上游限流时按恢复时间冷却；未给时间时短冷却并逐次延长，立即换号继续。",
            "rate_limit",
            &[429],
            "",
            "switch_account",
            "upstream",
            60,
            true,
            900,
            "auto",
        ),
    ];

    error_rules::attach(meta, classes, rules)
}
