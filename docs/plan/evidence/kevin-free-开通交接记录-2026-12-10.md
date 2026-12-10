# kevin-free 种子客户开通交接记录

日期：2026-12-10（CST）
流程依据：`docs/plan/evidence/种子客户手工开通流程-2026-12-09.md`（Step 5）
租户：kevin-free（首发阶段第一个真实种子客户）

## 一、租户与套餐

| 项目 | 内容 |
|---|---|
| tenant id | 3 |
| 租户名 | kevin-free |
| 套餐 | free |
| 状态 | active |
| owner Telegram user id | 8985093017（TENANT_OWNER） |
| 联系邮箱 | kevin24518@gmail.com |
| 配额 | 1000 条/天，超限拦截并通知，不收费（手工约定；代码是否自动执行配额未核实） |

## 二、采集身份

| 项目 | 内容 |
|---|---|
| identity id | 23 |
| 身份 | 控制 Bot @tg_monitor_contr_bot（tg_user_id 8983228141） |
| kind | bot |
| 状态 | offline（Bot 身份无长连接，正常） |
| identity_secrets | 有，kek_id `openbao:tgm-kek:v1`（2026-12-10 10:49:56 CST 登记） |

说明：identity 23 是控制 Bot 兼任 kevin-free 的采集 Bot（fei 2026-12-10 11:04 CST 确认“走 Step 3”）。identity 1 为系统占位，不可删除。identity 21 已删除。

## 三、订阅与规则

### 源频道

| 项目 | 内容 |
|---|---|
| source_subscriptions id | 7001 |
| tg_chat_id | -1005866462672 |
| 频道 | tgm-消息频道（@tgm_news666） |
| receiver_identity_id | 23 |
| Bot 角色 | administrator |
| authorized_by | 8985093017 |

原 4 个源频道（-1001866966388、-1002384410259、-1002313030131、-1001570359224）因 Bot 未加入、探针 `chat not found`，fei 2026-12-10 11:04 CST 决定删除并改用单一新源频道。

### 目标频道

| 项目 | 内容 |
|---|---|
| target_channels id | 18 |
| tg_chat_id | -1004431202271 |
| 频道 | TGMdemo（@tg_monitor_demo） |
| sender_identity_id | 23 |
| Bot 角色 | administrator，can_send=true |
| 探针 | SUCCEEDED（generation 1） |

### 关键词（exact，enabled）

| id | 关键词 |
|---|---|
| 18 | 凡人修仙传 |
| 19 | 修罗武神 |
| 20 | 牧神记 |

### 规则（COPY，rule_versions 快照 v1 各 1 条）

| rule id | 关键词 | 目标 |
|---|---|---|
| 16 | 18 凡人修仙传 | target 18 |
| 17 | 19 修罗武神 | target 18 |
| 18 | 20 牧神记 | target 18 |

## 四、对客文档与五条缺口

- 对客文档版本：**v1.1**（fei 2026-12-09 15:24 CST 决定；相对 v1.0 仅第 4 条改为 G5 实测口径 RPO=1h、RTO≈3min；无单独法务审阅，fei 的决定即分发授权）。
- 五条缺口（单实例单点、无值班、无 SLO、RPO/RTO、容量未实测）已包含在 v1.1 文档内，一并披露，不可单挑。
- 租户确认：kevin-free 的 owner 即 fei 本人；fei 2026-12-09 15:24 CST 批准 v1.1，即为租户侧确认。

## 五、Step 0 备份锚点

- 路径：`/home/tgmtest/.local/state/tgm-target-infra-20261130/kevin-free-anchor-20261209/anchor-kevin-free-20261209.dump`
- 大小：308,271 字节
- SHA-256：`d089cbdede63b793141c4654cc24318ee020e284d1592c361bc27383ec07ff00`

## 六、Step 4 端到端验证结果

部署版本：`0.1.0-candidate.48542072574.1.884616941247`（PR #189，dev 88461694；bot-gateway PID 2418373，active）。

### 积压消息（2026-12-10 20:17 CST）

轮询消费 Bot API 积压的 5 条更新（update_id 364264234–364264238，源频道消息 2–6），全部入库 `canonical_events`。

| 源消息 | 内容 | 匹配 | 投递 |
|---|---|---|---|
| 5 | 凡人修仙传 更新到第几集了？ | 凡人修仙传 → rule 16 | 目标消息 299，DONE，延迟 2613ms |
| 6 | 牧神记现在第几集了？ | 牧神记 → rule 18 | 目标消息 300，DONE，延迟 524ms |
| 2、3、4 | 未命中关键词 | 不匹配 | 不投递 |

### 实时消息（2026-12-10 20:26 CST）

fei 实发“牧神记 牛”（源频道消息 7）：轮询实时抓取入库（canonical 510309），命中牧神记 → rule 18，COPY 投递到目标频道消息 301，DONE，延迟 585ms。确认轮询持续工作，不只是一次性清积压。

### 其他验证

- 投递成功证明真实平台 api_id/api_hash 的 `bot_sign_in` 正常，API_ID_INVALID 已解决。
- RLS 隔离双向检查通过。
- 轮询期间有一次瞬时请求失败（20:18:06），之后无报错，循环自行恢复。

## 七、试运行与 G6 观察窗

- 试运行开始：2026-12-10（本记录交付、租户即 fei 收到通知之日）。
- G6 观察窗自此起算：至少 2 周（至 2026-12-24），且最近 2 周无 P1 故障。
- G6 其余三项仍待真实用量：配额与计费生效、自助注册与建租户流程可用、成本模型已用真实用量校准。

## 八、待办与提醒

- **密钥轮换**：Bot token 与控制 Bot token、OIDC secret 曾在聊天中出现，开通完成后请轮换（本记录不含任何密钥原文）。
- **日志脱敏**：轮询失败请求的错误日志会打印完整 getUpdates URL（含 Bot token 明文），待修。
- **迁移债**：migration 0010 仍有 19 张表、40 处一参 `current_setting('app.tenant_id')`；auth_lookup 角色需在部署文档中固化。
- **KEK**：identity 23 已有真实 `identity_secrets` 行，Stage A 只读 dry-run 的前置（真实存量）已满足；按授权模板 §一逐项核对后，另行申请 Stage A，Stage B 需单独批准。
- **回滚**：停用只能改 `status='suspended'`、关 `enabled`、移出成员；`tenant_purge` 未授权，不得用于回滚。
