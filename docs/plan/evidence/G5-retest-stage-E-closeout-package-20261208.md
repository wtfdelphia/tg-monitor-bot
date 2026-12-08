# G5 修复版长测收尾包（阶段 E，草案）

- 任务：`G5-retest-stage-E-closeout-20261208`
- 状态：**草案—长测进行中—未执行**
- 长测：2026-12-08 13:38:30 CST 启动，20 万事件、2.4/秒，注入约 23.1 小时，
  预计 2026-12-09 约 12:47 CST 完成注入，之后排空、统计、清理归零。
- 判据：1000 订阅 / 20 万事件日，端到端 P99 < 10s，零 Telegram 外呼。
- 本包只规定收尾步骤与核对清单，不授权删除、不授权裁决通过。
  删除须用按收尾实测范围新建的 round3 工具（先隔离副本验证，再上 Rocky）；
  裁决通过须由维护人 WTFGEDelphia 按 §六逐项核对后签字。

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
| 1 | 注入完成 | 200,000 事件，2.4/秒 | | |
| 2 | 排空 | unfanned=0、unprocessed=0、open=0 | | |
| 3 | 延迟 | P99 < 10s（P50/P95/max 一并记录） | | |
| 4 | 计数对账 | 事件=投影=任务；日志/dedup 按 join 对账 | | |
| 5 | 零 Telegram 外呼 | 全部任务经 SQL 桩完成 | | |
| 6 | 磁盘/WAL | 收尾时磁盘充足，无归档失败新增 | | |
| 7 | 收尾锚点已取并校验 | pg_dump SHA-256 + `pg_restore -l` | | |
| 8 | round3 工具隔离副本验证通过 | run_id 与归零复核 | | |
| 9 | Rocky 清理执行与独立归零复核 | run_id 与复核时间 | | |
| 10 | 文档回填完成 | 执行记录/授权模板/出口复核/阶段包 | | |
| 11 | G5 裁决 | pass / fail（附证据） | | |

## 七、执行记录（收尾时填）

- （待填：排空完成时间、延迟数、峰值、锚点 SHA、round3 工具 SHA、副本验证 run、
  Rocky 执行 run、归零复核时间、VACUUM、回填提交、裁决结果）
