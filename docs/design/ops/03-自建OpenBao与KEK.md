# 自建 OpenBao 与 KEK

本文记录单机部署 OpenBao Transit 的运行边界和 `tgm` 配置。OpenBao 与应用同机时，
不能抵抗主机 root 被攻陷，也不等同于云 KMS、HSM 或独立安全域；生产启用前仍需完成
主机恢复、seal key 离线保管、审计日志留存与维护责任确认。

## 一、服务边界

- OpenBao 只监听 `127.0.0.1:8200`，TLS 校验保持开启；应用不接受远程 OpenBao 地址、
  HTTP、跳转或跳过证书校验。
- Transit key 使用 `aes256-gcm96`、`derived=true`、`convergent_encryption=false`。
  `tgm` 把 `{tgm:tenant_id, tgm:identity_id}` 编成 JSON 后 Base64，作为 Transit `context`；
  key 的 derived 模式使上下文参与派生，错误身份不能解密。
- 使用默认 Shamir seal 时，初始化输出的 key shares 与初始 root token 只在受控初始化终端短暂出现。
  shares 不放在该 VM、备份或仓库；丢失达到阈值的 shares 将永久失去解封能力。
- 持久化 storage 和 TLS 私钥由独立 `openbao` 系统用户拥有；备份必须视为密钥材料，
  限制访问并验证恢复流程。OpenBao audit device 应先在隔离环境核对脱敏，再投入使用。

## 二、Transit 策略与角色

每个应用角色使用独立 token，禁止把 root token 或管理 token 注入应用。示例 key 名为
`tgm-kek`；创建策略时替换为实际 key 名：

```hcl
path "transit/encrypt/tgm-kek" {
  capabilities = ["update"]
}
```

`control-plane` 只使用以上策略。`bot-gateway`、`mtproto-worker` 和 `delivery` 各自使用独立策略：

```hcl
path "transit/encrypt/tgm-kek" {
  capabilities = ["update"]
}

path "transit/decrypt/tgm-kek" {
  capabilities = ["update"]
}
```

token 由管理员在 OpenBao 内按角色签发，分别写入对应 `0600` 环境文件；不得共享文件、
继承 shell 环境或写入日志。control-plane 的启动自测还会验证 decrypt 被拒绝；
其余角色需通过加密往返自测。策略修改后必须重新运行这些负例。

当前客户端不续期 OpenBao token。隔离验收使用短期 token；生产启用前必须另行确定
token 轮换/续期及服务重启流程，不能把短期验收 token 当成长期运行凭据。

## 三、Transit key 与应用配置

首次创建 key 时显式设置 `derived=true` 且关闭 convergent encryption。确认 Transit key
实际版本后，把以下值写入每个需要 KEK 的角色环境文件：

```text
TGM_KEK_BACKEND=openbao
TGM_OPENBAO_ADDR=https://127.0.0.1:8200
TGM_OPENBAO_TOKEN=<该角色专用 token>
TGM_OPENBAO_KEY=tgm-kek
TGM_OPENBAO_KEY_VERSION=1
TGM_OPENBAO_CACERT=<可选的绝对 PEM 路径>
```

自签 CA 文件必须是 root 或服务用户拥有、不可被组/其他用户写入的普通 PEM 文件。
`TGM_OPENBAO_KEY_VERSION` 固定写入版本，`identity_secrets.kek_id` 为
`openbao:<key>:v<version>`。**不得只提高版本号或直接换后端**：当前凭据读取路径要求
数据库 `kek_id` 与当前 KEK 完全一致。存量密文必须先经 `tgm kek-rewrap`
逐行重包（提案 `docs/plan/proposals/KEK-rewrap-tool.md`），失败恢复与回滚流程
仍需在迁移已有身份前单独演练并批准。

离线检查示例：

```bash
tgm serve --role delivery --env-file /etc/tgm/delivery.env --check-config
```

该检查验证角色白名单、必填项、Transit key 名、HTTPS 回环地址、key version 和 CA 文件属性；不连接 OpenBao。
真实启动的 KEK 自测会连接 Transit。OpenBao 不可用或策略不满足时，服务必须失败关闭。

## 四、存量密文重包

把已有身份从 local-kms/KMS 迁到 OpenBao 前，先用 `tgm kek-rewrap` 重包存量
`dek_ciphertext`（提案 `docs/plan/proposals/KEK-rewrap-tool.md`）：

```bash
# 第一步：只统计与逐行验证，不写任何行
TGM_PROFILE=production \
TGM_DB_URL_KEK_REWRAP=postgres://kek_rewrap:<pw>@127.0.0.1:5432/tgm \
TGM_LOCAL_KEK=<源后端密钥族> \
TGM_OPENBAO_ADDR=https://127.0.0.1:8200 TGM_OPENBAO_TOKEN=<目标 token> \
TGM_OPENBAO_KEY=tgm-kek TGM_OPENBAO_KEY_VERSION=1 \
tgm kek-rewrap --source-backend env --target-backend openbao

# 第二步：带批准记录执行（--max-rows 用第一步的 scanned 值）
tgm kek-rewrap --source-backend env --target-backend openbao \
  --execute --approval-ref <批准记录编号> --max-rows <scanned>
```

规则与边界：

- `--source-backend` 与 `--target-backend` 必须是不同种类（env、kms、openbao）；
  同种类共用环境变量族，无法区分两个实例。
- 默认只统计与验证；`--execute` 必填 `--approval-ref`。生产重包另需责任方
  独立批准范围与窗口。
- 写前用目标后端回读验证；任何一行失败即整批停止，已提交的租户不回滚。
  重跑只处理仍为旧 `kek_id` 的行，天然续传；命中 `--max-rows` 会置停止标志。
- 重包经 0025/0053 触发器推进该身份的目标探针代次：重包后目标频道会被重新探测。
- 重包完成并确认四角色以新后端启动正常后，再撤掉环境文件里的
  `TGM_KMS_ENDPOINT` / `TGM_KMS_ENDPOINT_INSECURE_ACK` 覆盖。

## 五、隔离验收

隔离验收应使用临时数据目录、临时 Transit key 和测试 token，不复用生产 token、生产 key、
数据库或租户凭据。验收并记录：

- CA 校验成功；HTTP、非回环地址、缺配置、错误 key version 均被拒绝。
- 每个角色单独通过配置预检；control-plane 的 decrypt 权限负例失败，其余角色通过往返。
- 同一 DEK 在原 tenant/identity context 可解；改变任一 ID 后解密失败。
- OpenBao 错误响应不把 token、DEK 或响应正文透出到错误和日志。
- 停止并移除本轮临时容器、网络、存储与测试 token；生产服务和数据保持不变。

隔离容器或开发模式的测试结果不能证明生产 seal shares、存储、备份、审计、告警或恢复已经就绪。
