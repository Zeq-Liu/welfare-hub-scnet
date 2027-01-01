//! RSA 加密：SCNet 的账号密码要用客户端那把固定公钥做 PKCS#1 v1.5 加密。
//!
//! ── 为什么自己实现填充 ──────────────────────────────────────
//! rsa crate 的 `encrypt` 要一个 `CryptoRngCore`，而 wasm32-unknown-unknown
//! 上没有 getrandom 实现。宿主的 `random.v1` 已经能取随机字节，把它包成
//! 一个 RngCore 就够了 —— 比引 getrandom 的 wasm 后端干净。

use agent2api_wasm_sdk::{host, json};
use rand_core::{CryptoRng, RngCore};
use rsa::pkcs8::DecodePublicKey;
use rsa::{Pkcs1v15Encrypt, RsaPublicKey};

/// SCNet 客户端内置的 RSA 公钥（SubjectPublicKeyInfo, base64 DER）。
///
/// 与 magpie-scnet-auth 用的那把一致 —— 它来自 scnet-client 二进制，
/// 服务端固定信任这一个 key。换了上游就得跟着换。
const PUBLIC_KEY_B64: &str = "MFwwDQYJKoZIhvcNAQEBBQADSwAwSAJBALaXEnbjI6fjy+t9W9AiO/KS0q+b/OZFS+7ykinLbiriUx9P8BcuuHnVbXNiZp5jW70eVGBtX4DhGUPzJa1YT/8CAwEAAQ==";

/// 把宿主的 random.v1 包成 rand_core 的 RNG。
///
/// 只在 RSA 填充里用：每次加密要 32 字节非零随机数。
///
/// ── 为什么带 `ok` 标志 ──────────────────────────────────────
/// `RngCore::fill_bytes` 的签名不能返回错误，而 RSA PKCS#1 v1.5 的填充随机量
/// **必须**是真随机：用常量兜底会让同一份明文的密文可预测（重放/离线猜测）。
/// 所以失败时只置位，由 `encrypt` 检查后中止 —— 宁可报错，不产出一个看起来
/// 正常、实际不安全的密文。
struct HostRng {
    ok: std::cell::Cell<bool>,
}

impl HostRng {
    fn new() -> Self {
        Self { ok: std::cell::Cell::new(true) }
    }
}

impl RngCore for HostRng {
    fn next_u32(&mut self) -> u32 {
        let mut buf = [0u8; 4];
        self.fill_bytes(&mut buf);
        u32::from_le_bytes(buf)
    }

    fn next_u64(&mut self) -> u64 {
        let mut buf = [0u8; 8];
        self.fill_bytes(&mut buf);
        u64::from_le_bytes(buf)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        let Ok(raw) = host("random.bytes", json!({ "length": dest.len() })) else {
            self.ok.set(false);
            return;
        };
        let Some(text) = raw.as_str() else {
            self.ok.set(false);
            return;
        };
        let Ok(bytes) = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            text,
        ) else {
            self.ok.set(false);
            return;
        };
        if bytes.len() < dest.len() {
            self.ok.set(false);
            return;
        }
        dest.copy_from_slice(&bytes[..dest.len()]);
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

impl CryptoRng for HostRng {}

/// 用 SCNet 的公钥加密一段明文，返回 base64。
pub fn encrypt(plain: &str) -> Result<String, String> {
    let der = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        PUBLIC_KEY_B64,
    )
    .map_err(|error| format!("公钥解码失败：{error}"))?;
    let key = RsaPublicKey::from_public_key_der(&der)
        .map_err(|error| format!("公钥解析失败：{error}"))?;
    let mut rng = HostRng::new();
    let encrypted = key
        .encrypt(&mut rng, Pkcs1v15Encrypt, plain.as_bytes())
        .map_err(|error| format!("加密失败：{error}"))?;
    if !rng.ok.get() {
        // 宿主随机数不可用：不用常量填充凑一个密文出去。
        return Err("宿主随机数不可用，已中止密码加密（请检查插件 random.v1 能力）".to_string());
    }
    Ok(base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        &encrypted,
    ))
}
