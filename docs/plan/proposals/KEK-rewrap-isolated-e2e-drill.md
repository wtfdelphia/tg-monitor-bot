# 隔离重包端到端演练（真实 OpenBao Transit + 备份恢复链）

任务 id：`KEK-rewrap-isolated-e2e-drill`。

状态：维护人已批准，PR #165 已合入 `cloud/dev`。上游依赖包括 OpenBao 后端（`KEK-selfhosted-compat`
§3.2）、`tgm kek-rewrap` 工具（`KEK-rewrap-tool`，PR #158）、阶段 0–7 生产部署与
备份固化（执行方案 §9.1–§9.10）、接管与 local-kms 下线（§9.11–§9.12）。

2026-12-03 开发机初验已完成限行续跑、Transit 读回和合成备份恢复，探针失效检查失败。
实测结果见执行方案 §9.13，修复范围见 [`KEK-rewrap-probe-rls`](KEK-rewrap-probe-rls.md)。
同日按该修复提案落地 0066 迁移后复验通过（运行编号 `tgm-rewrap-drill-6e3af95c81ab`），
结果见执行方案 §9.14，§十一 状态转为 `rewrap_isolated_e2e_drill=pass`。

## 一、背景与缺口

重包的生产执行条件是「隔离失败恢复演练通过且生产备份可恢复」
（`KEK-selfhosted-compat` §八）。初验前，已有证据分为三段：

1. 库级测试：`crates/db/tests/kek_rewrap.rs` 9 个测试覆盖中断续跑、部分失败
   保留已提交租户（REWRAP-9）、验证失败不写行、触发器作废探针、受限角色边界。
   但它们用 `RenamedKek`（两个换名的 `EnvKek`）代理新旧后端——**没有一次重包
   经过真实 Transit 调用**。
2. 隔离运维：`scripts/openbao-ops-acceptance.mjs` 8 项通过，含快照恢复到新实例后
   原密文可读；但恢复出来的实例没有跑过重包，恢复演练与重包演练从未衔接。
3. 备份点：阶段 7 固化了重包前 PostgreSQL 备份点（dump + roles.sql，离机副本，
   双端哈希一致），但该备份从未被用于「恢复 → 注入 → 重包」的链路。

开发机初验用合成数据覆盖 CLI 的默认只读模式、`--execute --approval-ref` 和
`--max-rows`，以及故障后的数据库状态。生产备份的可恢复性由独立复核裁决。

## 二、现状约束（已核对 `cloud/dev@7579092`）

- 重包只换 DEK 的包裹层：`UPDATE identity_secrets SET dek_ciphertext, kek_id`，
  DEK 与其余密文列不动（`KEK-rewrap-tool` §二）。
- `kek_id` 格式：openbao 后端为 `openbao:<key>:v<version>`；读取路径只接受与运行
  后端完全相同的 `kek_id`（`crates/db/src/credentials.rs` 的 `KekMismatch`）。
- 重包必须用独立的 `TGM_DB_URL_KEK_REWRAP` 连接（受限角色 `kek_rewrap`，迁移
  0065），与 `app_user`、owner 隔离（`eng/01` §二、`ops/03` §四）。
- 配置预检拒绝源与目标同后端（`RewrapSameBackend`）；openbao 族要求
  `TGM_OPENBAO_ADDR` / `TOKEN` / `KEY` / `KEY_VERSION` 四件齐全
  （`crates/core/src/config.rs` 的 `check_kek_rewrap`）。
- 阶段 7 备份点在登记生产系统 `172.20.44.131`，离机副本在控制机
  `~/tgm-offsite-backups/`（0400 + manifest）；执行方案 §9.10 记录未读取过备份内容。

## 三、方案

### 3.1 演练环境（全部隔离，零生产写入）

开发机使用带随机名称的临时 PostgreSQL 17.11 和 OpenBao 2.7.3 容器。
两者共享无外网的网络空间，仅通过容器内回环访问。演练使用合成密文、自签 CA
与独立服务端证书、临时 `EnvKek` 和带短期 token 的目标 Transit key
`drill-dst:v1`（`derived=true`、`convergent_encryption=false`）。

### 3.2 演练步骤（新增 `scripts/kek-rewrap-isolated-drill.py`）

1. 对新建隔离库执行 `tgm migrate`，核对迁移 0065 已应用。
2. 注入三个租户共五条合成凭据，源端为 `local:env:v1`，确认旧凭据可读。
   生成包含这批旧密文的合成备份，保存凭据、探针和迁移账本基线。
3. 以 `--source-backend env --target-backend openbao` 运行 `tgm kek-rewrap`。
   默认只读应扫描五行、改写零行。核对 `app_user` 和执行时缺少 `--approval-ref` 均被拒绝。
4. `--execute --approval-ref <演练编号> --max-rows 2`：断言第一批提交、
   停止标志置位、剩余行仍为旧 `kek_id`。
5. 保留待重包行时 seal 隔离 OpenBao，核对执行失败且行和探针快照不变。
6. 解封后续跑，断言只处理剩余三行。经目标 Transit 解包后核对全部五条原始凭据，
   再重跑确认零行改写。
7. 通过 `pg_restore` 恢复合成备份，核对迁移账本、旧密文和探针与基线一致，
   使用源 KEK 读回五条合成凭据。
8. 布置后续租户的合成坏行，确认该租户事务回滚且此前提交保留。
9. 核对各批次的探针快照。已重包行对应目标的代次须推进一次，状态须为
   `PENDING`，旧结果须清空。此判据失败时演练整体返回失败。
10. 清理本轮容器和临时材料，输出汇总报告。

### 3.3 输出

- 演练报告归档 `docs/plan/evidence/`，记录源码版本、各步结果、合成备份 SHA-256
  与清理结果。阶段 7 生产备份的哈希及恢复结果由获批复核单独登记。
- 报告结论写回执行方案 §十一：`rewrap_isolated_e2e_drill=pass/fail`。

## 四、不做什么

- 不在生产库写任何行；不执行生产重包（`production_rewrap_execute` 维持
  `not-authorized`）；不动生产 OpenBao 与六角色服务。
- 不新增迁移、不改表结构、不动 `scripts/` 既有脚本（只新增一个演练脚本）。
- 不把演练结论当作「生产重包已具备数据条件」——生产仍是 0 行，执行授权另走
  `生产KEK重包授权模板`。

## 五、验证

- 开发机准备固定版本镜像、Python 的 `cryptography` 模块、OpenSSL 与
  同源码构建的 Linux `tgm`，运行
  `python3 scripts/kek-rewrap-isolated-drill.py --binary target/debug/tgm`。
  Rocky 复验沿用同一合成数据场景，执行窗口由维护人独立批准。
- 触及 `scripts/`（保护路径）：本提案批准后，实现经 `scripts/ai-driver/ai-gates.sh`
  全量，数据库卡口由驱动重跑裁决。
- 演练成功判据：3.2 第 3–9 步全部通过且第 10 步清理后无残留。

## 六、判据出处

`KEK-selfhosted-compat` §五、§七、§八（隔离演练与生产授权分离）；
`KEK-rewrap-tool` §六 REWRAP 测试族；执行方案 §七（重包失败恢复演练的对应关系）、
§9.9/§9.10（备份与恢复链）、§十一（状态登记）；`ops/03` §四、§八、§十。

## 七、批准后的顺序

1. 开发机初验后按 `KEK-rewrap-probe-rls` 修复并复验通过，随本提交合入。
2. 2026-12-04 维护人批准在登记生产系统（零真实数据）构造合成密文，走通真实
   `tgm kek-rewrap` 阶段 A/阶段 B 闭环（执行方案 §9.15）；六角色候选验收
   与 0066 迁移随演练完成。
3. 演练报告已归档（执行方案 §9.15、§十一）。
4. 按生产授权模板复核具体旧 `kek_id` 的存量、旧 KEK 的可用性、备份可恢复性和回滚条件，
   再申请阶段 A（dry-run）与阶段 B（执行）。新入库的 OpenBao 密文无需向当前 key 重包。
