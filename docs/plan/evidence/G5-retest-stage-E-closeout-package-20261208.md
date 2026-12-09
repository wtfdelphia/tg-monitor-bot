# G5 修复版长测收尾包（阶段 E，已执行）

- 任务：`G5-retest-stage-E-closeout-20261208`
- 状态：**已执行—G5 裁决 pass（2026-12-09）**
- 长测：2026-12-08 13:38:30 CST 启动，20 万事件、2.4/秒，注入约 23.1 小时，
  预计 2026-12-09 约 12:47 CST 完成注入，之后排空、统计、清理归零。
- 判据：1000 订阅 / 20 万事件日，端到端 P99 < 10s，零 Telegram 外呼。
- 本包只规定收尾步骤与核对清单，不授权删除、不授权裁决通过。
  删除须用按收尾实测范围新建的 round3 工具（先隔离副本验证，再上 Rocky）；
  裁决通过须由维护人 WTFGEDelphia 按 §六逐项核对后签字。

- 执行：2026-12-09，fei 授权正式裁决签字、文档回填、六角色停服、PR #181 合入。
  收尾锚点 → round3 清理已执行完毕，裁决结果见 §六，执行记录见 §七。

## 一、长测夹具（已实测，收尾时复核）

| 对象 | 范围 |
|---|---|
| 订阅 source_subscriptions | id 6001–7000，tenant 1：6001–6500，tenant 2：6501–7000，title='loadtest-source' |
| 规则 rules | id 13（tenant 1）、14（tenant 2） |
| 关键词 keywords | id 16（tenant 1）、17（tenant 2），word='LOADTEST' |
| 目标频道 target_channels | id 16（tenant 1）、17（tenant 2），title='loadtest-target' |
| 夹具身份 identities | id 18（tenant 1）、19（tenant 2），display_name='loadtest-sender' |
| 事件 canonical_events | id 自 310304 起；上限、message_date 范围、tg_message_id 范围收尾时实测填入 |
| 接收身份 identities.id=1 | **永不删改** |

预期量级（收尾时实测为准，不得先入为主）：事件/投影/任务各 200,000；
delivery_logs 与 notify_dedup 按任务 join 实测（若有重试，日志行数可能超过
任务数）；订阅 1,000；关键词/规则/rule_versions/目标频道各 2；身份 2。

## 二、收尾顺序

1. 等注入完成（200,000）且 `loadtest.sh` 排空循环退出：
   unfanned=0、unprocessed=0、open=0，日志出现 `== latency ==` 行。
   不用 `finish.sh` 的退出或统计代替排空证明（未起 `finish.sh`）。
2. 独立复核（第二连接、第二时点，只读）：
   事件/投影/任务/日志/dedup 计数；P50/P95/P99/max（`latency.sql`）；
   monitor CSV 峰值（canonical_max、unfanned_max、tasks_open_max、pg_conns_max）；
   积压最老年龄（应为 0）；确认零 Telegram 外呼（全部任务经 SQL 桩完成）。
3. 裁决（§六）：P99 < 10s 且计数对账一致 → pass；否则 fail 并保留证据，
   进入下一轮修复，不自动计为通过。
4. 收尾前取新锚点（pg_dump -Fc，SHA-256 记录，`pg_restore -l` 校验）。
5. 按 §三建 round3 清理工具 → 隔离副本验证 → Rocky 执行 → 独立归零复核
   → `VACUUM (ANALYZE)`。旧轮次工具与 round2 工具均绑定各自旧范围，禁止复用。
6. 回填文档：执行记录 §五、授权模板 §六、G3-G5 出口复核新节、
   本包状态改为“已执行”，并记 G5 裁决结果。
7. 服务去留：六角色收尾后停还是留，须 fei 决定；不自动停，不自动恢复。
8. PR #181 合入：只在 fei 明确说合入时合入。

## 三、round3 清理工具做法

模板：`control-probes/g5-cleanup-tool-round3.template.sh`（由 round2 工具派生，
范围占位符 `__...__` 未填时拒绝执行）。
收尾时按实测填入：事件 id 上下限、message_date 上下限、tg_message_id 上下限、
身份 id、订阅 id 范围、关键词/规则/频道 id、每步预期数上限。
填完后先在隔离副本验证（锚点恢复 → dry-run → 全量 → 归零复核），
再上 Rocky 执行。验证与执行的 run_id、SHA-256、行数记入 §七。

## 四、停止条件

- 注入中途 loadtest/monitor 进程退出、任一角色重启或掉线、磁盘不足 2 GB、
  WAL 归档超过 5 GB、unprocessed 持续上涨：先停注入（经 fei 同意）、保全证据，
  不自动清理、不自动裁决。
- 排空超过 2 小时仍未归零：停下核对，不视为通过。

## 五、回滚

- 二进制回滚：旧候选 `0.1.0-candidate.47139630594.1.790d771eabde` 仍在原位；
  切回符号链接并重启六角色（须 fei 同意）。
- 数据回滚：收尾前锚点（§二第 4 步）与部署前锚点 `c39ca4ba…`。

## 六、裁决检查单

| # | 项 | 判据 | 结果 | 核对人/时间 |
|---|---|---|---|---|
| 1 | 注入完成 | 200,000 事件，2.4/秒 | pass：200,000/200,000，注入完成约 2026-12-09 12:47 CST | WTFGEDelphia / 2026-12-09 |
| 2 | 排空 | unfanned=0、unprocessed=0、open=0 | pass：三项均为 0，done=200,000 | WTFGEDelphia / 2026-12-09 |
| 3 | 延迟 | P99 < 10s（P50/P95/max 一并记录） | pass：P99 2.526s（P50 1.467 / P95 2.243 / max 7.528） | WTFGEDelphia / 2026-12-09 |
| 4 | 计数对账 | 事件=投影=任务；日志/dedup 按 join 对账 | pass：五表各 200,000，无重试膨胀 | WTFGEDelphia / 2026-12-09 |
| 5 | 零 Telegram 外呼 | 全部任务经 SQL 桩完成 | pass（日志证据）：日志 4 处 stub，telegram API 无匹配 | WTFGEDelphia / 2026-12-09 |
| 6 | 磁盘/WAL | 收尾时磁盘充足，无归档失败新增 | pass：完成时磁盘 11G 空，WAL 67MB；清理后 WAL 约 4K | WTFGEDelphia / 2026-12-09 |
| 7 | 收尾锚点已取并校验 | pg_dump SHA-256 + `pg_restore -l` | pass：49,353,497 字节，SHA-256 1e6fe5ed…c9a99bc，637 项 | WTFGEDelphia / 2026-12-09 |
| 8 | round3 工具隔离副本验证通过 | run_id 与归零复核 | pass：dry-run 20261209T140816Z-1467238，全量 20261209T140827Z-1467467，归零复核通过 | WTFGEDelphia / 2026-12-09 |
| 9 | Rocky 清理执行与独立归零复核 | run_id 与复核时间 | pass：run 20261209T141139Z-365868（14:11:39–14:18:00），归零复核 14:18:36 | WTFGEDelphia / 2026-12-09 |
| 10 | 文档回填完成 | 执行记录/授权模板/出口复核/阶段包 | pass：执行记录 §九、授权模板 §六/§七、出口复核 §二十二、本包 §七（本次提交） | WTFGEDelphia / 2026-12-09 |
| 11 | G5 裁决 | pass / fail（附证据） | **pass**：P99 2.526s < 10s，计数对账一致，夹具已归零 | WTFGEDelphia / 2026-12-09 |

## 七、执行记录（收尾时填）

- 排空完成：注入完成约 2026-12-09 12:47 CST（按 2.4/秒精确步调推算；13:16 检查时已确认完成），
  排空归零（unfanned=0、unprocessed=0、open=0、done=200,000；dead/pending/sending/failed 全部为 0）。
- 延迟：n=200000，P50 1.467s / P95 2.243s / P99 2.526s / max 7.528s（判据 P99 < 10s，通过）。
  短测先行：3000 事件 P99 2.568s（2026-12-08 13:12–13:33 CST）。
- 峰值（monitor CSV，2722 行）：unfanned 5、unprocessed 5、tasks_open 9、pg_conns 28、
  tenant_events 199,965、tasks_done 199,965；canonical 最终计数 SQL 实测 200,000
  （CSV 首尾标记行非数值，quick 脚本未打印 canonical_max，不补造）。
- 收尾锚点：`~/.local/state/tgm-target-infra-20261130/g5-closeout-20261209-anchor/tgm-closeout-20261209.dump`，
  49,353,497 字节，SHA-256 `1e6fe5ed2e6393044d7775d0bda950721ceb8461d4310dd8280b19b25c9a99bc`，
  `pg_restore -l` 637 项，2026-12-09 13:50 CST。
- round3 工具：`control-probes/g5-cleanup-tool-round3.sh`，SHA-256
  `93f7c851405de62dca14b84e843ba0355d014206fad9ca61d017143a58bb2bdd`，
  填入实测范围（事件 310304–510303，message_date 2026-12-08 05:38:30.526062+00 至
  2026-12-09 04:47:21.944389+00，tg_message_id 1–20000），提交 61dbd0e 至 PR #181。
- 副本验证（开发机隔离 Postgres 17.11，锚点恢复）：dry-run
  `20261209T140816Z-1467238` 通过；全量 `20261209T140827Z-1467467` 通过
  （工具计 1,001,008 行），独立归零复核通过（夹具 0，身份 1 保留）。
- Rocky 执行：dry-run `20261209T141131Z-365654` 通过；全量
  `20261209T141139Z-365868`，2026-12-09 14:11:39–14:18:00 CST，10 步全部按预期删除，
  工具计 1,001,008 行，实际删除 1,001,010 行（含 2 行 rule_versions 级联删除，规则 13/14）。
- 归零复核：独立复核 2026-12-09 14:18:36 CST，全部夹具计数为 0，身份 1 保留，
  非夹具关键词剩 2，身份总数 1；`VACUUM (ANALYZE)` 已做；六角色 active，NRestarts 0；
  磁盘 9.7G 空，WAL 约 4K。
- 执行中事件：2026-12-09 14:13:32 CST Kevin 虚拟机重启一次，Rocky 清理进程未中断，自行跑完。
- 回填提交：本次提交（执行记录 §九、授权模板 §六/§七、出口复核 §二十二、本包 §六/§七）。
- 裁决结果：**G5 pass**（§六逐项核对，维护人 WTFGEDelphia 签字，2026-12-09；
  批准来源：fei 2026-12-09 指令“正式裁决签字、文档回填、六个服务停了吧，PR #181 合入”；
  核对执行：Kevin 作为维护人受托核对人）。
- 服务去留：六角色已按 fei 决定停服（2026-12-09 14:22 CST，全部 inactive，无残留进程）。
- PR #181：本次任务合入（见 PR 记录）。
