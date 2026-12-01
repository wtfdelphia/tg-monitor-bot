# 自建密钥服务兼容方案：OpenBao 正式后端 + local-kms 过渡端点

任务 id：`KEK-selfhosted-compat`。

状态：维护人于 2026-12-01 批准（PR #154 合入后「批准 开始实现」）。过渡方案（§3.1）按本节顺序先实施。

## 一、背景与缺口

登记生产系统（`WP8-PROD-DESIGNATION-20261201-01`，OCI 免费虚拟机为最终部署目标）上，`control-plane`、`bot-gateway`、`mtproto-worker`、`delivery` 四个角色结构性无法启动：`TGM_KEK_BACKEND` 只接受 `kms` 与 `env`，`env` 在 production 下被 `KekError::ProductionRefused` 拒绝（ADR-0012），`kms` 走 AWS KMS。四个角色不启动，`/metrics` 所在的 control-plane 也起不来，G5 指标门槛因此双重受阻（G3-G5 出口复核 §十三）。

责任方要求两个方案都做，并给出一个最终兼容形态：

1. 正式方案：密钥服务自建在同一台虚拟机上，用 OpenBao，安全属性完整（密钥明文不落盘、有访问策略与审计）。
2. 过渡方案：零成本尽快让四角色跑起来，且该环境不放真实租户凭据，用 `local-kms`（AWS KMS 本地模拟）。必须先解决 endpoint 覆盖问题，并明确它不是生产级密钥服务。

## 二、现状约束（已核对 `cloud/dev@23a384b`）

- `Kek` trait（`crates/core/src/kek.rs`）只有 `wrap`、`unwrap`、`kek_id` 三个方法，加密上下文经 `KekContext` 绑定租户与身份。新增后端不需要改 trait。
- `KmsKek`（`bins/tgm/src/kms_kek.rs`）用 `RegionalKmsEndpointResolver` 丢弃一切自定义 endpoint，强制按 ARN 区域解析到真实 AWS 地址。这是防 endpoint 劫持的既有保护，测试 `production_endpoint_resolver_ignores_custom_endpoints_and_uses_arn_region` 锁着它。local-kms 不能靠配置接入。
- `build_kek`（`bins/tgm/src/main.rs`）按 `TGM_KEK_BACKEND` 两分支分发。
- AWS SDK 只在 `bins/tgm`，不进 `core` 依赖树（ADR-0012 的分层）。新后端应保持这个分层。

## 三、方案

### 3.1 过渡：显式 opt-in 的 KMS endpoint 覆盖

新增可选变量 `TGM_KMS_ENDPOINT`，仅当**显式设置**时生效：

- 未设置时行为与现在完全一致，`RegionalKmsEndpointResolver` 的保护不变。
- 设置时把 SDK 的 endpoint 指到该地址，供 `local-kms` 这类 AWS KMS 协议兼容实现使用。
- 护栏：production 下设置 `TGM_KMS_ENDPOINT` 必须同时设置 `TGM_KMS_ENDPOINT_INSECURE_ACK=local-dev-only`，否则拒绝启动。该确认值写进环境文件，使「这个部署用的是非生产级密钥服务」在配置层面不可忽略，并进入启动日志。
- ARN 校验保持不变：local-kms 侧创建符合现有 `key_arn_parts` 形状的密钥（`arn:aws:kms:<region>:<12位账号>:key/<id>`）。
- 不新增后端种类，`TGM_KEK_BACKEND=kms` 不变。

记录边界：使用该覆盖的部署在证据与配置注释中标明 `key_service=local-kms; not-production-grade`，不得放入真实租户凭据。

### 3.2 正式：OpenBao Transit 后端

新增 `TGM_KEK_BACKEND=openbao`：

- 新类型 `OpenBaoKek` 放在 `bins/tgm`（与 `KmsKek` 同层），实现 `Kek`：`wrap` 对应 Transit `encrypt`，`unwrap` 对应 `decrypt`，`KekContext` 作为 Transit 的 `context`（base64）传入，保证密文绑定租户与身份；`kek_id` 取 key 名加版本。
- 配置项：`TGM_OPENBAO_ADDR`（如 `https://127.0.0.1:8200`）、`TGM_OPENBAO_TOKEN`（仅 `update` 权限的 transit 专用 token，0600 环境文件）、`TGM_OPENBAO_KEY`（transit key 名）。TLS 校验默认开启；自签证书只接受显式 `TGM_OPENBAO_CACERT` 路径，不提供跳过校验的开关。
- production 下三个变量全为必填，缺任一项拒绝启动；`env` 后端的 production 拒绝保持不变。
- OpenBao 本身以单实例部署在同一虚拟机，transit key 为 `convergent-encryption` 关闭的默认 AES-GCM，密钥明文不落盘。部署步骤与 systemd unit 进 `docs/design/ops/`，不进应用仓库的运行路径。

### 3.3 兼容关系

两个方案共用同一把数据库与同一套 `identity_secrets` 行格式，按 `kek_id` 区分密文来源（ADR-0011 的轮换形状）。从 local-kms 过渡到 OpenBao 时，存量密文用旧后端解开、用新后端重包，不需要停机迁移方案（租户数少时逐把重包即可）。两者不互相依赖：只批过渡方案时正式方案不动，反之亦然。

## 四、不做什么

- 不放宽 `env` 后端的 production 拒绝，不把 KEK 明文放进环境。
- 不改 `Kek` trait 与 `core` 的依赖。
- 不在本提案实施 OpenBao 的部署自动化之外的密钥托管（无 HSM、无云端解封）。
- 不把 local-kms 覆盖写成生产密钥服务，不在使用它的环境放入真实租户凭据。

## 五、验证

- 配置单测：未设 `TGM_KMS_ENDPOINT` 时 endpoint 解析与现有测试一致；production 下缺 `TGM_KMS_ENDPOINT_INSECURE_ACK` 拒绝启动；ack 值不匹配拒绝。
- `OpenBaoKek` 单测：用桩 HTTP 服务验证 wrap/unwrap 往返、context 不匹配时解密失败、错误响应不含 token 与明文。
- 集成：local-kms 容器上四角色 `--check-config` 与启动自测通过；OpenBao 容器上同样路径通过，并验证一次密文从 local-kms 重包到 OpenBao 后可解。
- 卡口：`scripts/ai-driver/ai-gates.sh` 全量。触及 `config.rs` 的必填/白名单逻辑属于配置安全面，实现前以本提案获批为准。

## 六、实施记录

### 6.1 过渡方案（2026-12-01）

`TGM_KMS_ENDPOINT` 覆盖已落地：

- `KmsKek::from_arn` 只在该变量非空时把 SDK endpoint 指到给定地址；为空时 `RegionalKmsEndpointResolver` 的行为与测试保持原样。
- `check_kek_backend` 增加 endpoint 与确认值参数：production 下设置了 endpoint 但 `TGM_KMS_ENDPOINT_INSECURE_ACK` 不是逐字的 `local-dev-only` 时拒绝启动；development 不要求确认；空值等于没设。
- 两个变量登记进 `known_names` 与 KEK 角色的 `allowed` 集，`--check-config` 与启动预检都传给检查。
- 测试：配置侧覆盖确认值的四种情况；客户端侧断言覆盖地址确实收到 Encrypt 请求，且共享配置里的其他 endpoint 不生效。

使用该覆盖的部署必须在证据中标明 `key_service=local-kms; not-production-grade`，不得放入真实租户凭据。正式方案（§3.2 OpenBao）尚未实施。

## 七、批准后的顺序


1. 过渡方案（3.1）先落地，登记系统用 local-kms 把四角色与指标路径跑通，证据标明非生产级。
2. 正式方案（3.2）随后落地，同机 OpenBao 替换 local-kms，密文重包，撤掉 insecure ack。
3. 两步各自独立提交、各自过卡口。

判据出处：ADR-0011、ADR-0012；`docs/design/eng/01-配置与Secret.md` §二、§三；`docs/design/ops/01-上线就绪与运维.md` §一（指标门槛）；G3-G5 出口复核 §十三、§十四。
