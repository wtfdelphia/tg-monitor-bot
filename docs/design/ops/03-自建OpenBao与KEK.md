# 自建 OpenBao 与 KEK

本文记录单机部署 OpenBao Transit 的运行边界和 `tgm` 配置。OpenBao 与应用同机时，
不能抵抗主机 root 被攻陷，也不等同于云 KMS、HSM 或独立安全域。

截至 2026-12-04，登记生产系统上的阶段 0–7（预检、安装、初始化、Transit key 与
角色 token、审计、备份恢复、重包前备份点固化）与四角色接管均已完成，记录在
`docs/plan/evidence/生产OpenBao部署与备份准备执行方案-2026-12-02.md` §9.1–§9.15
与 §十一；shares 离线保管（§9.4）、审计留存（§9.7）与维护责任均有对应记录。
原导语「生产启用前仍需完成」各项的前提已不成立；真实存量密文重包与生产扫描
仍是独立授权事项（§四、`生产KEK重包授权模板-2026-12-02.md`），不因本导语更新而放开。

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
  独立批准范围与窗口，申请格式见 `docs/plan/evidence/生产KEK重包授权模板-2026-12-02.md`。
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

隔离运维验证（持久化、重启与 seal、审计脱敏、快照备份与恢复、token 轮换、systemd unit 语法）由 `scripts/openbao-ops-acceptance.mjs` 执行，镜像、检查项与实测要点记录在 `docs/plan/proposals/KEK-selfhosted-compat.md` §6.3。

隔离容器或开发模式的测试结果不能证明生产 seal shares、存储、备份、审计、告警或恢复已经就绪。

## 六、部署模型

OpenBao 以**独立 systemd 服务**运行，与 `tgm` 应用二进制、应用镜像、安装器和应用角色 unit 分开管理。应用发布不得安装或升级 OpenBao，不得执行初始化、创建 Transit key、签发 token 或自动 unseal。OpenBao 版本、二进制 SHA-256、配置摘要和维护记录单独归档；升级不随应用发布自动发生。

本项目单机部署基线使用 OpenBao Integrated Storage（Raft）单节点，API 仅监听 `127.0.0.1:8200`，集群地址仅监听回环 `127.0.0.1:8201`。这是单机持久化方案，不提供主机故障冗余，也不抵抗同机 root 被攻陷。改变存储后端、监听边界或 seal 类型需先复核本手册和隔离恢复证据。

路径基线如下；部署前由运维确认文件系统、空间、SELinux 标签和备份目的地，不得把备份放在唯一数据盘上作为唯一副本：

| 路径 | 内容 | 所有者与权限 |
|---|---|---|
| `/etc/openbao/config.hcl` | 服务配置 | `root:openbao`，`0640` |
| `/etc/openbao/tls/` | TLS 证书与私钥 | 目录 `root:openbao`，`0750`；私钥 `root:openbao`，`0640` |
| `/var/lib/openbao/` | Raft 持久化数据 | `openbao:openbao`，目录 `0700` |
| `/var/log/openbao/` | 审计文件（仅隔离验证通过后启用） | `openbao:openbao`，目录 `0700`，文件 `0600` |

证书必须包含 `127.0.0.1` 的 IP SAN，应用以 `https://127.0.0.1:8200` 验证证书。不要为方便而改用 HTTP、通配监听或关闭证书校验。证书续期需在维护窗口内完成，并验证应用实际使用的 CA 与证书链。

配置文件示例：

```hcl
ui = false
api_addr = "https://127.0.0.1:8200"
cluster_addr = "https://127.0.0.1:8201"

storage "raft" {
  path = "/var/lib/openbao"
  node_id = "openbao-single-node"
}

listener "tcp" {
  address = "127.0.0.1:8200"
  cluster_address = "127.0.0.1:8201"
  tls_cert_file = "/etc/openbao/tls/server.crt"
  tls_key_file = "/etc/openbao/tls/server.key"
}
```

systemd unit 示例：

```ini
[Unit]
Description=OpenBao Transit service
After=network.target

[Service]
User=openbao
Group=openbao
ExecStart=/usr/local/bin/bao server -config=/etc/openbao/config.hcl
Restart=on-failure
RestartSec=5s
UMask=0077
LimitMEMLOCK=infinity
AmbientCapabilities=CAP_IPC_LOCK
CapabilityBoundingSet=CAP_IPC_LOCK
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
StateDirectory=openbao
StateDirectoryMode=0700
ReadWritePaths=/var/log/openbao
KillSignal=SIGINT
TimeoutStopSec=60s

[Install]
WantedBy=multi-user.target
```

将示例保存为 `/etc/systemd/system/openbao.service` 前，必须在相同 OpenBao 版本和目标发行版的隔离机验证配置解析、unit 语法、SELinux 访问与正常停止行为。unit 不含 token、seal share 或自动 unseal 脚本。安装时固定经校验的 OpenBao 二进制版本；先创建 `openbao` 系统用户与目录，再安装配置和证书，执行 `systemd-analyze verify` 与 OpenBao 配置校验，之后才启动服务。不得在应用安装器中复制这些步骤。

首次部署的操作顺序：

1. 核对已批准的 OpenBao 版本、官方校验材料与二进制 SHA-256；创建无登录 `openbao` 用户，按表格设置目录所有权、权限和 SELinux 标签。
2. 放置经校验的 TLS 证书和私钥、配置文件与 unit；执行 `systemd-analyze verify /etc/systemd/system/openbao.service`。OpenBao 配置本身须在隔离机以固定版本前台启动验证，不能假定存在通用的离线 `-verify-only` 参数。
3. 执行 `systemctl daemon-reload`、`systemctl enable --now openbao.service`，用 `systemctl status openbao.service`、`journalctl -u openbao.service` 和 TLS 校验的 `bao status` 检查启动结果。不得把 `curl -k` 或关闭 TLS 校验当作健康检查。
4. 完成下一节的一次性初始化、人工保管 shares、创建 Transit key/策略及角色 token 后，记录服务版本、配置摘要、监听地址和操作引用；只归档脱敏结果。

日常服务操作使用 `systemctl status|start|stop|restart openbao.service`，维护后检查 `systemctl is-active openbao.service` 和 `bao status`。`bao status` 显示 sealed 时不得启动依赖 KEK 的应用角色；不得用 `systemctl enable --now` 代替人工解封流程。停服前先按维护安排停止或排空依赖服务，正常停止后确认没有 OpenBao 进程仍访问数据目录。

## 七、初始化、seal 与解封

初始化是一次性人工操作，不放入自动部署脚本、cloud-init、systemd `ExecStartPre` 或 CI。首次启动后由获授权的运维人员通过经过 TLS 校验的本机管理会话执行 `bao operator init`。初始化输出的 shares 和初始管理凭据不得重定向到文件、终端录制、日志、剪贴板历史、工单或仓库；逐份交由批准的离线保管流程。shares 阈值、保管位置、恢复责任人与可用性要求必须在启用前形成受控记录，不能由部署脚本自行选定。

初始化前再次确认这是**全新、空的数据目录**，不是恢复目录；检查命令不得把 `bao operator init` 放入 shell 脚本或自动化记录。由授权人员在无终端录制的交互式终端执行初始化，按受控方案分开交付 shares，确认每份接收后再退出会话。初始 root token 只在建立受限管理身份期间保留在当前受控会话，不复制到环境文件。

初始 root token 仅用于首次配置与创建受限管理身份，完成后立即撤销；日常运维不得使用 root token。Transit key 创建、策略和角色 token 签发均需显式人工操作并归档非敏感的操作编号、key 名/版本和策略摘要，不归档 secret 值。

OpenBao 重启后按 seal 设计保持 sealed，应用角色不得在服务启动脚本中执行 unseal。经授权人员核验服务二进制、配置、TLS 和存储后，按规定的 shares 阈值人工完成解封，再检查健康状态、审计设备及 Transit key 可用性；检查通过后再启动依赖 KEK 的应用角色。任何 share 丢失、无法达到阈值、seal 状态异常或身份校验失败都应停止切换，不得尝试从主机、应用环境文件或备份中寻找 share 副本。

人工 seal/unseal 只在已批准维护窗口内操作：用 `bao operator seal` 执行 seal；解封时多名 share 保管人按需在各自受控会话中逐份执行 `bao operator unseal`，不把 share 写在命令参数、变量、文件或记录中。达到阈值后再次检查 `bao status`，然后检查策略允许/拒绝用例与审计写入。没有达到阈值、shares 身份/顺序有疑问、服务状态异常或审计不可用时停止，不尝试猜测或重复导出 shares。

日常停止使用 systemd 正常停止流程；不得直接删除 `/var/lib/openbao`。启动、重启、seal/unseal、TLS 续期及异常处置都需记录操作者、时间、变更引用和结果，不记录 token、share、DEK 或密文。

## 八、审计、备份与恢复

审计 device 必须先在隔离实例启用并检查输出脱敏。OpenBao 2.7.x 使用配置声明 audit device；在受控配置中加入以下 stanza 并重启服务，不能调用 API 动态启用：

```hcl
audit "file" "primary" {
  options {
    file_path = "/var/log/openbao/audit.log"
  }
}
```

应用前确认审计目录可写、权限为仅 OpenBao 服务身份可读，日志轮转与容量告警已配置；审计日志应按密钥材料级别保护，设置受控留存、外部副本和到期销毁边界。重启后执行一项不含真实数据的测试操作，确认日志落盘、权限、轮转和脱敏。审计未能写入、磁盘空间不足或日志出现 token/明文等敏感值时，停止生产启用并按事件流程处置。不能仅凭本地文件存在就声称审计留存和告警已验收。

备份应使用目标版本支持的 Raft snapshot 流程，例如经 TLS 与授权管理身份执行 `bao operator raft snapshot save <受控临时路径>`；文件创建后立即设为仅操作者可读，校验 SHA-256，再按批准流程转移至离机受控位置并清除临时副本。记录 OpenBao 版本、snapshot SHA-256、生成时间、操作者、受控存放引用和校验结果，不记录 token。备份副本应离开服务数据盘并限制读取；它与 seal shares 分开保管。snapshot、TLS 私钥和 shares 都按密钥材料管理，不能放入仓库、普通工单或未经批准的同机目录。Raft snapshot 的导出/恢复命令及兼容限制必须按固定 OpenBao 版本的官方文档核验。

恢复演练必须使用隔离主机或隔离 VM、独立数据目录、隔离网络和临时 TLS/身份材料；禁止连生产 PostgreSQL、Redis、S3/KMS 或 Telegram。**不得对正在运行或持有唯一数据的目录执行 snapshot restore。**先停隔离实例，将 snapshot 恢复到新的空数据目录或全新隔离实例，再使用另行保管的 shares 解封；验证 audit device、Transit key 名与版本、策略拒绝用例以及测试 DEK 的 wrap/unwrap。确认隔离应用能使用恢复后的测试实例后，销毁临时实例、凭据和中间文件并归档脱敏结果。不得把隔离恢复结果当作生产恢复证据。

生产备份访问、恢复演练和外部副本写入分别需要明确授权、时间窗口、操作者、停止联系人与结果保存位置。恢复失败、快照校验不符、shares 不足、策略权限扩大或审计脱敏失败时立即停止，不覆盖现有数据目录；生产恢复需先保全当前状态并由责任方批准恢复目标。

## 九、角色 token 与维护

应用客户端当前不续期 OpenBao token。生产启用前必须选择可实际执行的生命周期：token 有效期、轮换责任人、提醒方式、替换 token 的验证窗口和过期前恢复路径。不得把永不过期 token 当作省事方案，也不得把短期隔离 token 投入常驻服务。

逐角色轮换时先按既有策略创建新 token，将其写入对应 `0600` 环境文件，重启该角色并验证 Transit 自测和健康状态；确认新 token 生效后再撤销旧 token。一次只处理一个角色，control-plane 的 decrypt 拒绝测试必须继续通过。若服务无法用新 token 启动，恢复旧环境文件并撤销未使用的新 token；不得同时扩大策略来绕过失败。

OpenBao 升级与应用升级分开排期。升级前核实版本与变更说明、验证备份可恢复、固定新二进制 SHA-256，并在隔离实例执行配置、seal/unseal、审计与 Transit 验证。维护窗口内先停止或排空依赖 KEK 的应用角色，再停止 OpenBao；升级后人工解封并完成验收，最后逐个恢复应用角色。OpenBao 不可用时依赖 KEK 的操作应失败关闭，不得临时切换 `env`、local-kms 或旧 key/version。**不得假定旧版二进制可直接读取升级后的 Raft 数据**；升级回退必须符合目标版本的官方兼容说明。兼容性无法确认时，停止升级，不以覆盖数据目录或直接降级作为回滚。

配置变更回滚只恢复已核验的配置版本；程序回滚前必须确认它与当前 Raft 数据格式兼容。不得通过回退数据库 `kek_id`、覆盖现存 Raft 数据目录或复用已撤销 token 来回滚。若需要从 snapshot 恢复，必须使用空的隔离数据目录先完成演练，并另行批准生产恢复。密文重包失败恢复另按 `docs/plan/proposals/KEK-rewrap-tool.md` 的隔离演练记录执行，未完成该演练前不得安排生产重包。

### 9.1 token 生命周期正式条款（2026-12-04）

执行方案 §十 的草案经维护人 2026-12-04 批准，转为正式条款；执行方案 §十 标题已标注正式化出处。

- **有效期**：四角色与管理员 token 一律 `period=2160h`（90 天）、orphan 签发；客户端不自动续期（现状约束，见本节首段），到期前必须人工轮换。
- **当前到期基线**：现行有效 token 在执行方案 §9.6 恢复窗口（2026-12-02 23:25–23:50 CST）重签，按 90 天推算约 2027-03-02 到期；每次轮换后以 `bao token lookup` 的实际签发时间重新推算并更新本条。
- **提醒**：维护人日历条目，到期前 14 天（当前基线即 2027-02-16 前）必须就位；不引入额外监控。提醒未按时就位视为流程失误，须在到期日前补建并如实记录延误。
- **轮换流程**：按本节既有流程逐角色执行——先按策略创建新 token，写入对应 `0600` 环境文件，重启该角色并验证 Transit 自测与 `/healthz`，确认生效后撤销旧 token。一次一个角色；control-plane 的 decrypt 拒绝负例必须持续通过。
- **责任人**：`WTFGEDelphia` 单人负责签发、轮换、撤销与记录归档；无独立停止联系人，升级与回滚同一人。
- **撤销与恢复边界**：撤销一律按 accessor；§9.6 级联撤销事故后长期 token 全部 orphan，`token revoke` 前先确认无子 token 依赖。全部 token 失效时按 §9.6 预案恢复（临时开关 + PGP generate-root），恢复前先核对目标 OpenBao 版本对未认证 generate-root 的默认行为。
- **告警检查项**：轮换后四角色自测与 `/healthz` 复核纳入当次记录；OpenBao 审计日志出现应用侧 403 视为 token 异常信号，须当日核对。

## 十、生产启用检查点

以下各项均有独立证据后，才可申请生产服务切换；本节不是生产操作授权：

- 独立 systemd 服务、版本与 SHA-256、配置/TLS 权限、回环监听及 SELinux 访问已在隔离机验证。
- 初始化、shares 离线保管、人工 seal/unseal、管理员 token 撤销与角色策略已按责任方批准流程演练。
- 审计脱敏、日志留存/轮转/告警，以及 Raft snapshot 的离机保存、校验和隔离恢复均有结果记录。
- 四角色 token 生命周期与轮换流程可执行；不依赖未实现的客户端自动续期。
- 重包部分成功后的续跑、旧后端可读边界、OpenBao 目标不可用时的停止/恢复、探针代次副作用已在隔离副本演练。
- 生产备份点、数据范围、窗口、操作者、停止联系人、回滚条件和独立批准引用完整。

在这些条件满足前，现有 Rocky dev-mode Transit 验收只证明应用与 Transit API 的隔离兼容性；不证明生产 OpenBao 部署、生产密文重包或四角色切换已通过。
