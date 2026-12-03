# 隔离重包端到端演练（真实 OpenBao Transit + 备份恢复链）

任务 id：`KEK-rewrap-isolated-e2e-drill`。

状态：待批准。上游依赖已全部合入 `cloud/dev`：OpenBao 后端（`KEK-selfhosted-compat`
§3.2）、`tgm kek-rewrap` 工具（`KEK-rewrap-tool`，PR #158）、阶段 0–7 生产部署与
备份固化（执行方案 §9.1–§9.10）、接管与 local-kms 下线（§9.11–§9.12）。

## 一、背景与缺口

重包的生产执行条件是「隔离失败恢复演练通过且生产备份可恢复」
（`KEK-selfhosted-compat` §八）。现有证据链分三段，各自通过，但**合起来的形状
从未端到端跑过**：

1. 库级测试：`crates/db/tests/kek_rewrap.rs` 9 个测试覆盖中断续跑、部分失败
   保留已提交租户（REWRAP-9）、验证失败不写行、触发器作废探针、受限角色边界。
   但它们用 `RenamedKek`（两个换名的 `EnvKek`）代理新旧后端——**没有一次重包
   经过真实 Transit 调用**。
2. 隔离运维：`scripts/openbao-ops-acceptance.mjs` 8 项通过，含快照恢复到新实例后
   原密文可读；但恢复出来的实例没有跑过重包，恢复演练与重包演练从未衔接。
3. 备份点：阶段 7 固化了重包前 PostgreSQL 备份点（dump + roles.sql，离机副本，
   双端哈希一致），但该备份从未被用于「恢复 → 注入 → 重包」的链路。

此外 `tgm kek-rewrap` 的 CLI 外壳（`--source-backend`/`--target-backend` 配置预检、
`--dry-run` / `--execute --approval-ref`、`--max-rows` 停止标志）只在库函数层被测，
CLI 本身没有对着有行的数据库跑过。生产 `identity_secrets` 为 0 行，这条缺口只能
在隔离环境用合成数据补——这也是生产执行前的最后一次全链预演。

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

在登记生产系统上以临时 docker compose 栈搭建，项目名带随机后缀：

- **隔离 PostgreSQL**：与生产同版本大版本（17），从阶段 7 备份点恢复——先验证
  备份可恢复（演练的副产品），再作为演练库。
- **隔离 OpenBao**：`openbao/openbao:2.7.3`（与生产同版本，镜像
  `sha256:ba4b133e…`，见 `KEK-selfhosted-compat` §6.3），dev 模式、只绑回环。
  新建两把 Transit key：`drill-src`（v1，模拟旧代次）与 `drill-dst`（v1，目标），
  均为 `derived=true`、`convergent_encryption=false`；各配一个短期
  encrypt+decrypt token。
- **合成租户与身份**：造 3 个合成租户（`drill-*` 前缀）各 1–2 个身份行，
  `identity_secrets` 的 `dek_ciphertext` 用 `drill-src:v1` 包裹。数据全部合成，
  不导入任何真实租户内容。

红线：不使用生产 OpenBao、生产 `tgm-kek`、生产 token、生产数据库；不改动生产
栈的任何容器、服务或文件；备份文件在恢复后不回写原位置。

### 3.2 演练步骤（新增 `scripts/kek-rewrap-isolated-drill.py`）

1. 恢复备份 → `pg_restore` 进隔离库，断言迁移表完整。
2. 注入合成旧密文：以隔离 OpenBao 的 `drill-src:v1` wrap DEK，写
   `identity_secrets`，记录每行 `kek_id`。
3. `tgm kek-rewrap --dry-run`：断言 scanned 计数、0 写入、
   `TGM_DB_URL_KEK_REWRAP` 走 `kek_rewrap` 受限角色（`SELECT current_user` 断言）。
4. `--execute --approval-ref <演练编号> --max-rows 2`：断言第一批提交、
   停止标志置位、剩余行仍为旧 `kek_id`。
5. 续跑（`--max-rows` 放大）：断言只处理剩余行，全部换为 `drill-dst:v1`。
6. 可读性：用目标后端逐行解 DEK 并核对与注入时一致；用源后端解必须
   `KekMismatch`。
7. 探针副作用：断言重包后目标探针代次被触发器作废（复用
   `rewrap_invalidates_target_probes_via_the_trigger` 的断言形状）。
8. 失败关闭：seal 隔离 OpenBao，重跑必须失败且不留半行（事务边界）。
9. 旧备份可读：演练库被破坏后重新从备份恢复，断言旧 `drill-src:v1` 行原样可读
   ——对应生产回滚形状（恢复备份点即回滚）。
10. 销毁：移除容器、卷、网络、临时 key/token 与中间文件；输出汇总报告。

### 3.3 输出

- 演练报告归档 `docs/plan/evidence/`：每步结果、备份恢复耗时、演练用备份副本的
  SHA-256（与阶段 7 清单比对）、清理记录。
- 报告结论写回执行方案 §十一：`rewrap_isolated_e2e_drill=pass/fail`。

## 四、不做什么

- 不在生产库写任何行；不执行生产重包（`production_rewrap_execute` 维持
  `not-authorized`）；不动生产 OpenBao 与六角色服务。
- 不新增迁移、不改表结构、不动 `scripts/` 既有脚本（只新增一个演练脚本）。
- 不把演练结论当作「生产重包已具备数据条件」——生产仍是 0 行，执行授权另走
  `生产KEK重包授权模板`。

## 五、验证

- 新增脚本本身在控制机（172.20.66.24）无生产环境可跑，验证发生在登记生产系统
  的隔离栈内；脚本遵循 `scripts/openbao-ops-acceptance.mjs` 的清理纪律
  （结束移除本轮全部容器、卷、网络与临时凭据）。
- 触及 `scripts/`（保护路径）：本提案批准后，实现经 `scripts/ai-driver/ai-gates.sh`
  全量，数据库卡口由驱动重跑裁决。
- 演练成功判据：3.2 第 3–9 步全部通过且第 10 步清理后无残留。

## 六、判据出处

`KEK-selfhosted-compat` §五、§七、§八（隔离演练与生产授权分离）；
`KEK-rewrap-tool` §六 REWRAP 测试族；执行方案 §七（重包失败恢复演练的对应关系）、
§9.9/§9.10（备份与恢复链）、§十一（状态登记）；`ops/03` §四、§八、§十。

## 七、批准后的顺序

1. 批准本提案 → 实现 `scripts/kek-rewrap-isolated-drill.py` 与配套断言，
   卡口全绿后合入。
2. 在登记生产系统执行演练（需维护人在会话内给窗口批准；沿用阶段 5 的自动读
   shares 方式不适用——演练用隔离 OpenBao，独立初始化，shares 随栈销毁）。
3. 归档演练报告，更新执行方案 §十一。
4. 此后生产重包的前置仅剩「真实身份凭据入库」；届时按
   `生产KEK重包授权模板` 申请阶段 A（dry-run）与阶段 B（执行）。
