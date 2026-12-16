//! 账号三件套：normalize / view / identity。

use agent2api_wasm_sdk::{json, Error, Result, Value};

fn text(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| {
            value
                .get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
        })
        .unwrap_or("")
        .to_string()
}

pub fn view(secret: &Value) -> Value {
    let user_id = text(secret, &["userId"]);
    let user_name = text(secret, &["userName"]);
    json!({
        "name": if user_name.is_empty() { user_id.clone() } else { user_name.clone() },
        "userId": user_id,
        "userName": user_name
    })
}

pub fn identity(secret: &Value) -> Result<String> {
    let user_id = text(secret, &["userId"]);
    if user_id.is_empty() {
        return Err(Error::http(401, "账号缺少 userId，请重新登录"));
    }
    Ok(format!("scnet-{user_id}"))
}

pub fn identify(params: &Value) -> Result<Value> {
    let secret = params.get("secret").cloned().unwrap_or(Value::Null);
    identity(&secret).map(|id| json!(id))
}

pub fn show(params: &Value) -> Result<Value> {
    let secret = params.get("secret").cloned().unwrap_or(Value::Null);
    Ok(view(&secret))
}

/// 手工添加 / 登录提交：用账号密码换出真实会话，产出账号记录。
///
/// 网关「添加账号」统一走这个方法，三种来源都到这里：
///   · 登录表单（api 型）：payload = { methodIndex: 0, inputs: { username, password } }
///   · 直接粘贴凭据：      payload = { username, password } 或 { token }
///   · 文件导入：          source.kind = file_text / file_base64
///
/// 不实现它 = 501「插件不支持此操作」；只认顶层字段则登录表单永远取不到值
/// （网关把表单内容放在 **inputs** 下面）。
pub fn normalize(params: &Value) -> Result<Value> {
    // ── 按 source.kind 分派 ────────────────────────────────────
    // NormalizeSource 是 internally-tagged 枚举，只有 `manual` 有 `payload` 字段；
    // `file_text` / `file_base64` 把内容放在 `content`，`desktop` 两个都没有。
    // 只读 `source.payload` 会让文件导入拿到 `params.clone()`（顶层没凭据），
    // 用户看到的是「请填写账号密码」—— 与「不支持文件导入」是两件事。
    let source = params.get("source").cloned().unwrap_or(Value::Null);
    let kind = source.get("kind").and_then(Value::as_str).unwrap_or("");
    match kind {
        "file_text" | "file_base64" => {
            return Err(Error::http(
                400,
                "SCNet 不支持文件导入：请用「账号密码」方式添加（插件自动换会话）",
            ))
        }
        "desktop" => {
            return Err(Error::http(
                400,
                "SCNet 不支持本机客户端导入：请用「账号密码」方式添加",
            ))
        }
        _ => {}
    }
    let payload = source
        .get("payload")
        .cloned()
        .unwrap_or_else(|| params.clone());
    let inputs = payload
        .get("inputs")
        .cloned()
        .unwrap_or_else(|| payload.clone());

    let pick = |keys: &[&str]| -> String {
        let from_inputs = text(&inputs, keys);
        if !from_inputs.is_empty() { return from_inputs; }
        text(&payload, keys)
    };

    let username = pick(&["username", "userName", "account", "phone"]);
    let password = pick(&["password"]);
    let token = pick(&["token", "desktopToken"]);

    let session = if !username.is_empty() && !password.is_empty() {
        crate::login::login_by_password(&username, &password)
            .map_err(|error| Error::http(401, error))?
    } else if !token.is_empty() {
        crate::login::login_by_token(&token)
            .map_err(|error| Error::http(401, error.message))?
    } else {
        // 带上实际收到的键名：网关换过形状时，这条错误能直接指出是哪个字段没对上，
        // 不用再靠猜（顶层 / inputs / source.payload 三种形状都试过了）。
        let keys = payload
            .as_object()
            .map(|object| object.keys().cloned().collect::<Vec<_>>().join(","))
            .unwrap_or_default();
        let inner = payload
            .get("inputs")
            .and_then(Value::as_object)
            .map(|object| object.keys().cloned().collect::<Vec<_>>().join(","))
            .unwrap_or_default();
        return Err(Error::http(400, format!(
            "请填写 SCNet 的登录账号和密码（收到顶层键 [{}]，inputs 键 [{}]）",
            keys, inner
        )));
    };

    let secret = crate::login::secret_of(&session);
    let identity = identity(&secret)?;
    Ok(json!({
        "identity": identity,
        "public": view(&secret),
        "secret": secret,
        "desktop": false
    }))
}
