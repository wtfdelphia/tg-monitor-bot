# 配置与 Secret

本文是**配置项与密钥处理的唯一定义处**：配置从哪来、启动时校验什么、
KEK 的两种实现怎么共存。

信封加密的原理与「哪些组件有解密权」见 `../spec/05-安全与租户隔离.md` §七，
不在这里重复；本文只写落地形态。依赖版本见 `00-工程约定.md` §二。

---

## 一、唯一来源：环境变量

```text
生产   环境变量，由部署方的 secret 注入机制写入（见 ../ops/00-部署与运行时.md）
本地   .env（已在 .gitignore 里，不得提交）
```

**不引配置文件库，不做「文件 + 环境变量 + 命令行」三层覆盖。**
理由：三层覆盖的真实成本不是实现，是**排查时说不清某个值究竟从哪来** ——
而这个系统里说不清的那个值可能是 KEK 标识或数据库角色。
一层来源意味着 `env | sort` 就是完整事实。

两条硬约束：

```text
1 Secret 不走命令行参数 —— 同机任何进程 ps 可见
2 Secret 不写进镜像、不写进 compose.yaml 本体（用 env_file 指向 .env）
```

常驻服务通过 `--role` 选择角色（`00-工程约定.md` §一）；一次性鉴权清理命令通过
`--category` 选择固定类别。两者都不接收命令行 secret。

原生 systemd 应用模板使用 `tgm serve --role <role> --env-file <绝对路径>` 的受限
环境文件作为 Secret 注入载体，不增加覆盖层。运行前检查文件权限、属主和原有角色
白名单，并清空继承环境；`--check-config` 只做离线检查，不连接服务。路径、格式、
root/user 身份差异及启动步骤见 `../../../deploy/native/README.md` 的“应用配置与预检”。
不得把真实 Secret 写进发布包、示例、Git 或日志。

---

## 二、配置项清单

按 `--role` 和一次性管理命令分组。**某个角色不需要的项，就不该配给它** ——
这不是整洁，是最小权限的可执行形式：
`control-plane` 只拿得到 `kms:Encrypt`，它就**不可能**解密租户凭据（ADR-0032）。

| 变量 | 需要它的角色 | 说明 |
|---|---|---|
| `TGM_PROFILE` | 全部 | `production` / `development`，决定 §四 的严格程度 |
| `RUST_LOG` | 全部 | 默认 `info,sqlx=warn`，见 §4.5 |
| `TGM_DB_URL_APP` | 全部常驻角色 | `app_user` 的连接串，经 PgBouncer |
| `TGM_DB_URL_EXECUTION` | control-plane / mtproto-worker / delivery（bot-gateway 开轮询时亦需） | `app_user` 直连 PG，仅执行在线标记，不得走 transaction pooling；生产必填，开发未配置时复用直连业务参数。与业务池必须指向同一数据库，不能用 owner 或清理角色。校验时机分角色：production 下 control-plane / mtproto-worker / delivery 缺失由 preflight `check()` 拦；bot-gateway 轮询所需不在 `check()` 的必填判定内，配错到启动轮询读 token 时才报错（运行期校验，preflight 不拦） |
| `TGM_DB_URL_AUTH` | control-plane / bot-gateway | `auth_lookup` 的独立池（`../spec/05-安全与租户隔离.md` §3.7） |
| `TGM_DB_URL_OPS` | control-plane | `platform_ops`，只供 `admin_tx`（`00-工程约定.md` §4.2） |
| `TGM_DB_URL_OWNER` | 仅 `tgm migrate` | 持有 `tgm_owner` 的角色。`tgm_owner` 自身 `NOLOGIN`，本地为 `postgres`。**常驻进程不得持有** |
| `TGM_DB_URL_AUTH_CLEANUP` | 仅 `tgm cleanup-auth` | 必须直接以 `auth_cleanup` 登录，独立进程和环境文件；普通服务不得持有。仅配 `TGM_PROFILE`、此连接串及可选 `RUST_LOG`，拒绝混入业务、owner、KMS、Telegram、对象存储配置及 `DATABASE_URL` |
| `TGM_DB_URL_TENANT_CLEANUP` | 仅 `tgm cleanup-tenant` | 必须直接以 `tenant_cleanup` 登录，独立进程和环境文件；仅配 `TGM_PROFILE`、此连接串及可选 `RUST_LOG`。拒绝混入其他已登记凭据和 `DATABASE_URL`，普通服务及鉴权清理也不得持有 |
| `TGM_DB_URL_SHARED_CLEANUP` | 仅 `tgm cleanup-shared` | 必须直接以 `shared_cleanup` 登录，独立进程和环境文件；仅配 `TGM_PROFILE`、此连接串及可选 `RUST_LOG`。拒绝其他已登记凭据和 `DATABASE_URL`；普通服务及其他清理进程不得持有 |
| `TGM_DB_URL_MEDIA_CLEANUP` | 仅 fanout 的媒体清理 | 必须直接以 `media_cleanup` 登录，独立连接池；普通 fanout 查询仍使用 `TGM_DB_URL_APP`，不得把媒体清理权限回退给 `app_user` |
| `TGM_DB_URL_PLATFORM_CLEANUP` | 仅 `tgm cleanup-platform` | 必须直接以 `platform_cleanup` 登录，独立进程和环境文件；仅允许 profile、此连接串及可选日志配置，拒绝其他已登记凭据与 `DATABASE_URL`；普通服务和其他清理命令不得持有 |
| `TGM_DB_URL_TENANT_LIFECYCLE` | 仅 `tgm tenant-lifecycle` | 独立 `tenant_lifecycle` 登录，环境只含 profile、此连接串及可选日志配置，拒绝其他已登记凭据及 `DATABASE_URL`；不得交给普通服务和清理进程 |
| `TGM_DB_URL_TENANT_PURGE` | 仅 `tgm purge-deleted-tenants` | 必须直接以 `tenant_purge` 登录，独立进程和环境文件；仅配 profile、此连接串及可选 `RUST_LOG`，拒绝业务、owner、其他清理、KMS、Telegram、Redis、对象存储凭据和 `DATABASE_URL`；不得经过 PgBouncer |
| `TGM_DB_URL_G4_SCAN_SOURCE` | 仅 `tgm g4-fingerprint-scan trim` | 已批准恢复副本（裁剪源）连接。仅配 `TGM_PROFILE`、本命令连接串及可选 `RUST_LOG`；拒绝混入其他已登记凭据和 `DATABASE_URL`。源侧身份与读取范围由备份读取授权和 `g4_fingerprint_scan` 前置检查约束 |
| `TGM_DB_URL_G4_SCAN_DEST` | 仅 `tgm g4-fingerprint-scan trim/scan/destroy` | 一次性裁剪副本连接。扫描只输出聚合计数；副本无 `g4_scan_scope` 标记表即拒绝运行。环境边界同上 |
| `TGM_DB_URL_KEK_REWRAP` | 仅 `tgm kek-rewrap` | 必须直接以迁移 0065 创建的 `kek_rewrap` 受限角色登录，独立环境文件；仅配 profile、此连接串、两个后端变量族及可选 `RUST_LOG`，拒绝混入其他已登记凭据和 `DATABASE_URL`；只授 `identity_secrets` 两列与 `identities` 定向读，见 `C18` 审计（提案 `docs/plan/proposals/KEK-rewrap-tool.md`） |
| `TGM_REDIS_URL` | 全部常驻角色 | 仅唤醒信号，无正确性依赖 |
| `TGM_S3_ENDPOINT` / `TGM_S3_BUCKET` | delivery / mtproto / fanout | MinIO 或 S3。fanout 用它跑对象清理（WP-5-delivery-media 片 3 批准记录第 6 条） |
| `TGM_S3_ACCESS_KEY_ID` / `TGM_S3_SECRET_ACCESS_KEY` | delivery / mtproto / fanout | 对象存储的独立静态凭据，只能由 Secret 注入。**不走 AWS 默认凭据链**：默认链承载 KMS 身份，共用会让 KMS 角色顺带拿到桶权限（WP-5-delivery-media 片 2 批准记录） |
| `TGM_S3_REGION` | delivery / mtproto / fanout（可选） | 签名区域，默认 `us-east-1`；MinIO 不校验，AWS S3 必须与桶所在区域一致 |
| `TGM_PLATFORM_API_ID` / `TGM_PLATFORM_API_HASH` | 仅 delivery | 平台自己申请的 MTProto 应用凭据，只用于以租户 Bot Token `bot_sign_in`（ADR-0033）。`api_hash` 只能由 Secret 注入；其他角色出现即报多配 —— mtproto-worker 拿到它就能绕开租户自带 `api_id`（ADR-0013） |
| AWS 凭据配置：`AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` / `AWS_SESSION_TOKEN`、`AWS_PROFILE`、`AWS_CONFIG_FILE` / `AWS_SHARED_CREDENTIALS_FILE`、`AWS_REGION` / `AWS_DEFAULT_REGION`、`AWS_ROLE_ARN` / `AWS_ROLE_SESSION_NAME` / `AWS_WEB_IDENTITY_TOKEN_FILE`、容器凭据 URI / 授权 token、`AWS_EC2_METADATA_DISABLED` | control-plane / bot-gateway / delivery / mtproto | 由固定版本 `aws-config` 默认凭据链读取；静态 access/secret 必须成对，且不得与 `AWS_PROFILE`、`AWS_CONFIG_FILE`、`AWS_SHARED_CREDENTIALS_FILE`、`AWS_ROLE_ARN`、`AWS_WEB_IDENTITY_TOKEN_FILE` 或容器凭据 URI 并存（环境变量凭据优先，并存会让另一来源被静默忽略）；凭据来源不设为必填。`TGM_KEK_BACKEND=kms` 时必须设置 `AWS_EC2_METADATA_DISABLED=true`。已启用 `credential_process` 特性，供 OCI 目标形态（IAM Roles Anywhere 的 `aws_signing_helper credential-process`）使用；未启用 SSO。OCI 过渡形态用静态 key，目标形态用 `AWS_CONFIG_FILE` 指向的 profile；服务账户 HOME 下不放 `.aws/`，因为预检只看变量名，看不到默认路径的 profile 文件。OCI 部署的 IAM 模板与验收清单见 `../ops/02-OCI的KMS凭据接入.md`。拒绝 `AWS_ENDPOINT_URL`、`AWS_ENDPOINT_URL_KMS`、`AWS_ENDPOINT_URL_STS`、`AWS_EC2_METADATA_SERVICE_ENDPOINT` 与 `AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE`；KMS 请求 endpoint 默认由 key ARN 的 region 与 AWS partition 解析；`TGM_KMS_ENDPOINT` 是显式 opt-in 的覆盖（提案 KEK-selfhosted-compat §3.1），只用于 local-kms 这类非生产级模拟，production 下必须同时设置 `TGM_KMS_ENDPOINT_INSECURE_ACK=local-dev-only`，否则拒绝启动，使用该覆盖的部署不得放入真实租户凭据。默认凭据链各 provider 及 profile 内服务 endpoint 尚未逐项验收，见 PRE-003 验证记录 |
| `TGM_KEK_BACKEND` | control-plane / bot-gateway / mtproto / delivery | `kms` / `openbao` / `env`，见 §三。`control-plane` 只 wrap，必须使用仅 `encrypt` 权限的 OpenBao token；其他三个角色需 `encrypt` 与 `decrypt`。KMS endpoint 覆盖见上一行 |
| `TGM_KMS_KEY_ARN` | 同上（`backend=kms`） | KEK 在 KMS 里的标识 |
| `TGM_LOCAL_KEK` | 同上（`backend=env`） | base64 的 32 字节。`production` 下拒绝启动 |
| `TGM_OPENBAO_ADDR` | 同上（`backend=openbao`） | 本机 Transit 服务 HTTPS 根地址，仅接受回环 IP（如 `https://127.0.0.1:8200`）；不支持主机名、远程明文 HTTP 或代理 |
| `TGM_OPENBAO_TOKEN` | 同上（`backend=openbao`） | 每个角色分别注入独立 Transit token；control-plane 只允许 `transit/encrypt/<key>`，其余角色只允许 encrypt/decrypt 两条路径。必须由权限为 0600 的角色环境文件注入 |
| `TGM_OPENBAO_KEY` | 同上（`backend=openbao`） | Transit key 名；key 必须启用 `derived` 并保持 `convergent_encryption=false`，使 `KekContext` 参与派生且不复用相同明文的密文 |
| `TGM_OPENBAO_KEY_VERSION` | 同上（`backend=openbao`） | 正整数；固定该角色本次加密所用版本，写入 `kek_id=openbao:<key>:v<version>`。变更版本前必须完成另行批准的存量重包；当前数据库读取实现拒绝不同 `kek_id` |
| `TGM_OPENBAO_CACERT` | 同上（可选） | 本机 HTTPS 使用的自签 CA PEM 绝对路径；离线配置预检验证普通文件、属主/权限与 PEM 格式，不提供跳过 TLS 校验的开关 |
| `TGM_OIDC_BOT_ID` | control-plane | `id_token.aud` 的期望值 |
| `TGM_OIDC_ALG` | control-plane | 仅 `RS256` / `ES256`，满足 `openid profile` 登录；**验签算法从这里读，不从 token header 读** |
| `TGM_OIDC_REDIRECT_URL` | control-plane | 必须与 BotFather 登记的白名单一致 |
| `TGM_OIDC_CLIENT_SECRET` | control-plane | Telegram OIDC token exchange 的 Client Secret，只能由 Secret 注入 |
| `TGM_CONTROL_BOT_TOKEN` | control-plane | 控制 Bot 的 token（平台自己的，非租户凭据） |
| `TGM_CONTROL_BOT_SECRET_TOKEN` | control-plane | 控制 Bot Webhook 的 `secret_token`，只允许 `A-Za-z0-9_-`，长度 1–256 |
| `TGM_CONTROL_BOT_IDENTITY_ID` | control-plane | 控制 Bot Webhook 使用的 `identities.id` |
| `TGM_CONTROL_BOT_USERNAME` | control-plane | 控制 Bot 的公开 username，用于生成控制台扫码深链 |
| `TGM_LISTEN_ADDR` | control-plane | 默认 `127.0.0.1:8080`，见下方 |
| `TGM_METRICS_LISTEN_ADDR` | control-plane | 可选。设置后在该回环地址起私有 `/metrics` 监听（G5，`../ops/01-上线就绪与运维.md` §三）；不设置就不暴露指标。**必须是回环地址**，过宽配置被拒 |
| `TGM_DATA_BOT_SECRET_TOKEN` | bot-gateway | 数据 Bot Webhook 的 `secret_token`，只允许 `A-Za-z0-9_-`，长度 1–256 |
| `TGM_DATA_BOT_IDENTITY_ID` | bot-gateway | 接收该 Webhook 的 `identities.id`，必须指向 `kind='bot'` 的身份 |
| `TGM_BOT_GATEWAY_LISTEN_ADDR` | bot-gateway | 默认 `127.0.0.1:8081`，只监听反向代理内侧（Docker 形态例外见下方提示框） |
| `TGM_BOT_GATEWAY_POLLING` | bot-gateway（可选） | getUpdates 轮询开关（PR #187）。仅字面量 `true` 启用，默认关闭、只走 webhook；启用后与 webhook 并行、幂等键去重，种子期无公网入口时使用（`../ops/00-部署与运行时.md` §三） |
| `TGM_BOT_GATEWAY_POLL_TIMEOUT_SECS` | bot-gateway（可选） | 长轮询超时秒数，默认 30；解析失败回退 30，取值钳制到 0–50（Telegram 上限 50） |
| `TGM_BOT_GATEWAY_POLL_BASE_URL` | bot-gateway（可选） | Bot API 地址，默认 `https://api.telegram.org`；空值回退默认 |
| `TGM_DATA_BOT_TENANT_ID` | bot-gateway（轮询时必填） | 轮询绑定的租户 id，正整数且租户须存在。部署时配置，不从 `identities` 表反查（FORCE RLS 下裸池查询会报错，PR #187 实测）；不开轮询时不需要。运行期校验：不在 preflight `check()` 内，启用轮询启动时才校验缺失 / 非正整数 / 租户不存在，preflight 不拦 |
| `HTTP_PROXY` | control-plane / bot-gateway / delivery（可选） | 出站 HTTP 代理。control-plane 用 reqwest 调 Telegram HTTPS（OIDC token 换取 / JWKS / 控制 Bot Bot API）；bot-gateway 与 delivery 同为面向 Telegram 的角色，一并放行。未设置时直连。代理地址由部署时角色环境文件注入，本文不登记具体地址 |
| `HTTPS_PROXY` | control-plane / bot-gateway / delivery（可选） | 出站 HTTPS 代理，语义与 `HTTP_PROXY` 同；未设置时直连。代理地址由部署时角色环境文件注入，本文不登记具体地址 |
| `NO_PROXY` | control-plane / bot-gateway / delivery（可选） | 代理例外名单；命中者不走代理（如本地回环地址）。与上两行同批放行（PR #184） |

> **`TGM_LISTEN_ADDR` 默认绑回环，不绑 `0.0.0.0`。**
> 控制面自身**不做** TLS 终止与公网暴露，那是反向代理的职责
> （`../ops/00-部署与运行时.md`）。默认值选回环的理由是
> 配错时的失败方向：绑回环配错 = 连不上（吵闹），
> 绑 `0.0.0.0` 配错 = 无鉴权前置的服务直接上公网（安静）。
>
> **Docker 形态例外**：容器内须显式设 `TGM_LISTEN_ADDR=0.0.0.0:8080`
> 与 `TGM_BOT_GATEWAY_LISTEN_ADDR=0.0.0.0:8081`，否则宿主发布的端口
> 转发到容器网卡 IP、连不通回环监听；边界改由宿主侧只回环 published
> 与双网络划分执行，见 `../ops/00-部署与运行时.md` §0.1。native 形态
> 无此例外，保持默认回环。代码不对这两个变量做回环校验（只有
> `TGM_METRICS_LISTEN_ADDR` 强制回环），例外靠编排定版与拓扑断言守，
> 不是靠代码拦。

`TGM_DB_URL_OWNER` 那一行是硬纪律：owner 连接串只在迁移时存在。
若常驻进程能拿到它，`../spec/05-安全与租户隔离.md` §3.3 纪律 1
（应用角色非 owner）在运行时就失去意义 —— 不是策略被绕过，
而是有人可以用 owner 身份连进来。

> **这一格原先只写「`tgm_owner`」，读起来像个可以直接填进连接串的角色名。**
> 它不是：`scripts/init/01-roles.sql:3` 建的是 `CREATE ROLE tgm_owner NOLOGIN`
> —— 没有 LOGIN、没有密码，拿它做连接串必然
> `password authentication failed for user "tgm_owner"`。
> owner 身份靠同文件的 `GRANT tgm_owner TO postgres` 继承，
> 再由每个迁移文件自己 `SET ROLE tgm_owner`
> （`02-本地环境与迁移.md` §3.0）。本地实际可用的值是
> `postgres://postgres:pw@127.0.0.1:55432/tgm`。
>
> 这一格的意图（owner 权限只在迁移时存在）没变，变的是它不再像个角色名。
> 连带一处**没改的**：`scripts/audit-double-pass.sh` 把这个认证失败显示成
> `✗ 第一遍就是红的 —— 先修库`，把读者指向库的配置，而真因在连接串。
> 脚本没改（区分「红是因为断言还是因为连不上」要多一次探测，
> 收益不及复杂度）—— 撞上时先看 stderr 里有没有认证报错。

---

## 三、KEK 的两种实现

本地开发不该依赖云 KMS，所以从第一天起就要有两个实现共用一个 trait。
**这是当下就成立的需求，不是为将来预留**。

```rust
// crates/core/src/kek.rs
#[async_trait]
pub trait Kek: Send + Sync {
    /// 用 KEK 包裹 DEK，产出 identity_secrets.dek_ciphertext
    async fn wrap(&self, dek: &Secret<[u8; 32]>, context: &KekContext) -> Result<Vec<u8>>;
    /// 解开 DEK。上下文必须与 wrap 时一致。返回值用后必须 zeroize
    async fn unwrap(&self, ciphertext: &[u8], context: &KekContext) -> Result<Secret<[u8; 32]>>;
    /// 写入 identity_secrets.kek_id，用于将来分辨轮换代次
    fn kek_id(&self) -> &str;
}
```

`KekContext` 是 `{tgm:tenant_id, tgm:identity_id}`（ADR-0032）。`KmsKek` 作为 KMS
`EncryptionContext` 发出，`EnvKek` 编进 AES-GCM 的 AAD。键名是线上契约，改名会让已有密文解不开。
启动自测用固定的 `{0, 0}`，业务 id 从 1 起，不会撞上。

```text
KmsKek   生产。调 KMS 的 Encrypt / Decrypt，KEK 明文永不出 KMS
         kek_id = KMS 的 key ARN
EnvKek   本地。从 TGM_LOCAL_KEK 取 32 字节，AES-256-GCM 包裹 DEK
         kek_id = "local:env:v1"
```

`kek_id` 是列而不是常量的理由：它让 KEK 轮换可以增量做 ——
新 DEK 用新 KEK 包，旧行按自己的 `kek_id` 找对应 KEK 解开，
不需要一次性重包全部身份。`EnvKek` 的 `kek_id` 里带 `v1` 是同一个道理。

> **`EnvKek` 在 `TGM_PROFILE=production` 下必须拒绝启动。**
> 它的安全属性与 `KmsKek` 差一个量级（KEK 明文在进程环境里），
> 拿到库 + env 就能全解 —— 这正是本方案不采用「Fernet + 环境变量密钥」的理由。
> 若允许它在生产跑，信封加密就退化成了那个被否掉的方案。
> 这条检查放在 §四 的启动期，不是文档里的提醒。

DEK 的使用边界：`unwrap` 出来的明文只在一次加解密调用的生命周期内存在，
用后 `zeroize`。**不缓存解开后的 DEK** —— 缓存会把「进程内存快照」
变成一次全租户凭据泄漏，而 KMS 调用的成本远低于这个风险。

---

## 四、启动期校验

**原则：能在启动时发现的配置错误，绝不留到运行时。**
运行时发现的配置错误在这个系统里的形态通常是「静默少查了数据」或
「凭据解不开」，两者都难归因。

一条元规则：**把全部缺失项收集齐再一次性报错**，不要撞到第一个就退出 ——
按角色配十几个变量，逐个试错要重启十几次。

这条元规则最容易被**实现顺序**破掉，而不是被哪一条检查破掉：
`TGM_PROFILE` 是下面几项的输入（§4.5 要它判 production），所以最自然的写法是
先解析它、失败就早退 —— 于是它缺失或拼错时只报它一条，同时缺的别的变量
下一轮才看见。实际落地的形状是 `config::check` 收**未解析的原始值**
（`Option<&str>`），解析在函数内、失败也只是一条 problem。
代价是 profile 定不下来时 §4.5 那条**判不了**，所以它那两条报错的文案里
带了「§4.5 的日志过滤器检查跳过」—— 一条没跑的检查不能长得像一条通过的检查。

### 4.1 必填项与角色匹配

按 `--role` 取该角色的必填集（§二 的表），缺失项列表一次性打印。
**多配的项也要报** —— `control-plane` 上出现 `TGM_LOCAL_KEK`
说明部署模板把所有变量喂给了所有角色，那就让 §二 的权限收敛失了效。

### 4.2 数据库版本下限

```sql
SELECT current_setting('server_version_num')::int;
-- 需 ≥ 180006 / 170011 / 160015 / 150019 / 140024，按大版本各自取下限
```

低于下限直接拒绝启动。理由见 `../spec/05-安全与租户隔离.md`：
下限是 CVE-2026-14666 的修复版本，不是性能考量。

落地时（`crates/db/src/preflight.rs`）三处偏离了上面这段草图：

```text
1  用 current_setting 而不是 SHOW。SHOW 是 utility 命令、返回列名依版本而变；
   前者是普通函数调用，可以直接 query_scalar。
   经 PgBouncer 的 transaction 模式实测可透传（返回 170011），
   所以这一条不需要旁路直连

2  下限不是一个数字，是 (大版本, 下限) 的表。
   写成「≥ 170011」会让 18.0（=180000）被判为合规 —— 它比 170011 大，
   却没打 18 系的补丁。实测断言里 180000 必须红在 floor=180006

3  不在表里的大版本必须拒绝，不能放过。
   「不认识就通过」会让这条检查在下一个大版本发布时静默失效
   （13 与 19 都报 UnknownMajor）
```

判定逻辑与取数拆成两个函数，理由是**否定用例跑不起来**：
手边只有一个 17.11 的库，`VersionTooOld` 这条路径在集成测试里永远走不到，
而走不到的分支与不存在的分支在测试结果上长得一样。
拆开之后那两条路径在单元测试里可达，并且每个列出的大版本都验了
「下限过、下限减一红」。

### 4.3 运行时角色自检

这是启动期最有价值的一条，因为它把一条只能靠人看的纪律变成了机器断言：

```sql
SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user;
-- 两者都必须为 false，否则拒绝启动
```

`../spec/05-安全与租户隔离.md` §3.3 纪律 1 的原话是「配错了策略形同虚设，
而且不会报错 —— 静默失效」。上面两行 SQL 就是给那句「不会报错」补的报错。

同时检查**当前角色不是表 owner**：

```sql
SELECT count(*) FROM pg_tables
 WHERE schemaname = 'public' AND tableowner = current_user;
-- 必须为 0
```

这一条的失败方向不是「泄漏」而是「静默 0 行」：owner 受 `FORCE` 约束，
但通常没有匹配它的策略（`03-测试策略.md` §五 实测）。
两个方向都不可接受，所以一样拒绝启动。

**上面第一段 SQL 有一个缺口：继承自组的 BYPASSRLS 它查不到。** 实测：

```text
建一个 NOLOGIN 组角色带 BYPASSRLS，登录角色 IN ROLE 它，两者都 GRANT app_user
→ 登录角色自己的 rolbypassrls 是 f，上面那句 SQL 判为通过
→ SET ROLE app_user + app.tenant_id 填一个不存在的租户  → keywords 0 行
→ SET ROLE 到那个组                                     → 同一张表 2 行
```

所以实际落地的判据加了一段（`crates/db/src/preflight.rs`，
文中省掉了代码里的 `::text` 别名与 `ORDER BY 1 LIMIT 1` ——
后者只为取一条做报错文案，不影响判据）：

```sql
SELECT r.rolname, r.rolsuper, r.rolbypassrls
  FROM pg_roles r
 WHERE pg_has_role(current_user, r.oid, 'USAGE')
   AND r.rolname <> current_user
   AND (r.rolsuper OR r.rolbypassrls);
-- 必须 0 行
```

集成测试 `membership_in_a_bypassrls_role_is_caught` 钉的是这一段，
但它断言的是**报错的形状**（`role=pf_member` / `grantor=pf_group` /
`attr=BYPASSRLS`），不是上面那条 0 行 → 2 行的旁路本身 ——
后者是手工复现的，没进自动化。

`rolname <> current_user` 那一句是必需的：`pg_has_role` 对自己恒为真，
不排掉它则第一段 SQL 的结论会被这一段重复一遍。而**不要**把它放宽成
「排掉所有超级用户」—— 那会让这条断言对超级用户运行时永不触发
（同一个坑在审计断言 A2a 上踩过，见 `04-CI门禁.md`）。

校验通过时把**实际生效的角色名打进启动日志**。那一行是事后唯一能回答
「那次运行到底用的哪个角色」的证据。

### 4.4 KEK 往返自测

启动时对一个常量做一次 `wrap` → `unwrap` → 比对。
理由：KMS 的权限问题（key policy 写错、IAM 角色没绑上）
在不调用时完全看不出来，而第一次真实调用发生在某个租户添加凭据的时候 ——
那时的报错会被当成业务 bug 查。

`backend=env` 时这一步顺带校验 `TGM_LOCAL_KEK` 确实是 32 字节。

`control-plane` 不做往返，做 encrypt-only 自测（ADR-0032）：`backend=kms` 时 wrap 必须成功、
unwrap 必须失败，unwrap 竟然成功就拒绝启动 —— 那说明它的 IAM 多给了 `kms:Decrypt`。
`backend=env` 下 `EnvKek` 对称、必然解得开，只验 wrap，日志里写明「不验无解密权」。

### 4.5 日志过滤器

若 `RUST_LOG` 被显式指定且不含 `sqlx=warn`，在 `production` 下拒绝启动。
理由见 `00-工程约定.md` §五 第 3 条：sqlx 把绑定参数打进日志，
而 `identity_secrets` 的写入语句绑定的就是密文与 nonce。
这不是日志噪音问题，是密钥材料入日志。

### 4.6 不放在启动期的两件事

```text
RLS 配置是否完整   → tgm audit-rls（04-CI门禁.md）。它要读 pg_class/pg_policy，
                    属审计口径，放启动期会让每次重启都跑一遍全表扫描
会话变量残留       → 属隔离测试（03-测试策略.md）。它只在连接被复用之后才出现，
                    启动时连接池是全新的，此时检查必然通过 —— 假绿灯比不检查更坏
```

第二条值得记住：**一个必然通过的检查不是保障，是噪音。**

---

## 五、本文的局限

- §四 的六项校验**已全部实现并端到端实测**（`bins/tgm/src/main.rs` 的
  `preflight()` + `crates/db/src/preflight.rs`）。跑 `tgm serve --role ...`
  验过的场景：缺 `TGM_PROFILE`（与同时缺的另两项一次报三条）、
  `TGM_PROFILE=prod` 拼错（同样一次报三条，不是只报 profile 自己）、
  只给 `TGM_PROFILE`（一次性报两条缺失）、配齐通过、
  多配 `TGM_DB_URL_OWNER` 被拒、
  连接串指向超级用户被拒、`production` + `RUST_LOG=debug` 被拒而
  `development` 放过、KEK 32 字节通过 / 31 字节被拒 /
  `production` 下 `EnvKek` 被拒。另有两个分支只在集成测试里可达
  （`crates/db/tests/preflight.rs`）：**运行时角色是 public 表的 owner**
  与**从组继承来的 BYPASSRLS** —— 它们都要先造一个探针角色，
  拿现成的 `postgres` 测会在 `rolsuper` 那句先红，走不到这两个分支。
  `backend=kms` 已接入 KmsKek 与启动期往返自测；mock 协议测试覆盖请求形状、错误脱敏
  与明文长度检查。2026-10-16 已用授权的 `KmsTest` 会话完成真实 key 往返和项目内自测；
  生产 workload role、部署环境凭据链与生产网络仍需在生产就绪证据中确认
- §三 的 `Kek` trait 的 `Secret` 清零**只做到 bound 层面**：
  `Zeroize` 的 bound 是 `E0367` 逼出来的（`00-工程约定.md` §五
  那段 `Secret<T>` 草图照抄编不过，`Drop` 里要清零就得给 `T` 加 bound）。
  真正没验证的是**入包之前的中间拷贝** ——
  `Secret<[u8;32]>` 从 async 函数返回时途经的临时值不在 `Drop` 的管辖范围内，
  这需要看汇编或用 `Drop` 断言才能确认，目前都没做
- §二 的清单按当前设计推导，**必然会漏** —— 真实的漏项会在第一次部署时暴露。
  漏项的补法是补进本表，不是在代码里就地读一个新的环境变量
- 配置的**热重载不做**。改配置 = 重启进程。首发形态下这是可接受的，
  但它意味着调整日志级别也要重启
- KEK 轮换只有 `kek_id` 这个数据模型上的准备，**没有轮换流程**
  （谁触发、怎么灰度、旧 KEK 何时可停用）
