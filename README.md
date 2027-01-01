# AI 福利社 · SCNet 超算互联网

把国家超算互联网（SCNet）的模型额度接入 Agent2API。

## 装什么

SCNet 是曙光计算服务的账号体系。这个插件把它的 OpenAI 兼容接口
（`https://api.scnet.cn/api/llm/v1`）适配成 Agent2API 的 provider，
顺带做量包余额查询和会话自动续期。

## 登录

两种方式：

| 方式 | 需要 | 说明 |
| --- | --- | --- |
| 账号密码 | SCNet 账号 + 密码 | 插件自己换会话，密码 RSA 加密后提交 |
| 手机验证码 | 账号绑定的手机号 | 两步：发码、验码 |

登录成功后凭据存在 Agent2API 的账号库里，插件不另外落盘。

上游会话（JWT）实测约 20 分钟过期，插件会在对话前自动续期，不需要手动处理。

## 模型

走 `https://api.scnet.cn/api/llm/v1` 拉实时目录，不做内置快照。
模型数量随上游变化。

## 额度类型

SCNet 有三套并存的额度，插件都接：

| 类型 | 说明 |
| --- | --- |
| 量包 | 购买的资源包，按包列总量 / 余量 / 到期日 |
| 试用配额 | 每个模型自带的免费额度 |
| 套餐额度 | 已开通套餐时，套餐内的模型与额度 |

套餐模型（`-Event` 后缀）走独立的调用凭证，插件按模型自动选，
账号里只需要一套登录凭据。

## 余额

界面显示：

- 折叠卡一个总额（按 1:1000 折算成 token）
- 明细列表按量包 / 试用包 / Token Plan 分条列，带剩余量与到期时间

## 签到

上游没有独立的签到接口 —— SCNet 的「签到」就是桌面端登录后自动跑一遍
客户端活动领券。插件把这条链路接进宿主的签到：

- 只领 `clientActivity` 类型的活动：峰会互动、会员权益、机构介绍这类推广活动没有券，一并跳过
- 每天可领的活动随上游活动表变化，不是固定的一两个
- 结果按宿主六档状态回报：领到了 / 今天已领过 / 没有可领的活动 / 失败

宿主每天定时跑一次（可在「签到中心」配置），也能手动点。
签到记录、连续天数由宿主记账，插件不另存一份。

## 福利领取

「客户端每日领取 Token」这类活动除了签到，也能在「福利」里单独查和领。
查询只读，领取会打上游写接口。

## 权限

| 项 | 值 |
| --- | --- |
| 出网域名 | `https://www.scnet.cn`、`https://api.scnet.cn` |
| 内存 | 128 MiB |
| 并发 | 8 |

完整声明见 `wasm.json`。

## 构建

需要 Rust 与 `wasm32-unknown-unknown`：

```bash
rustup target add wasm32-unknown-unknown
cargo build --target wasm32-unknown-unknown --release
```

产物在 `target/wasm32-unknown-unknown/release/agent2api_wasm_scnet.wasm`。

SDK 用 [`ProvidersPlugin/Agent2Providers`](https://github.com/ProvidersPlugin/Agent2Providers)
的 `wasm/sdk`，走 git 依赖，不需要额外准备。

## 打包

```bash
node build.mjs
```

打成 `welfare-hub-scnet-0.1.0-wasm32-unknown-unknown.zip`，同目录附 `.sha256`。

## 安装

「插件 → 更多操作 → 从文件安装」，选打包出来的 zip。

## 许可

AGPL-3.0-only。
