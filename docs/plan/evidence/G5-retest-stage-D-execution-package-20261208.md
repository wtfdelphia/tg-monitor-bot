# G5 修复版复测：阶段 D 执行包（2026-12-08）

状态：**执行中—短测通过—长测进行中**

本包固定阶段 D（Rocky 候选部署、短测、正式长测）的执行前信息。阶段 C
（构建签名候选）与阶段 D 部署不互相授权；注入开始前须由维护人
WTFGEDelphia 逐项确认 §七。

## 一、候选

| 项 | 值 |
|---|---|
| 源码提交 | `cebd68c7b2ef12513cba1deed28a71c8c8980db6`（dev HEAD，PR #180，含 PR #179 修复 `2e4771b`） |
| 对应 push CI | run `47771259017`，status completed，conclusion success（2026-12-08 核对） |
| 候选构建工作流 | `binary-candidate.yml`，run `47987868920`，2026-12-08 12:36 CST 触发，12:45 CST 完成，conclusion success |
| 候选标签 | `candidate-47987868920-a1-cebd68c7b2ef`（GitHub Pre-release） |
| 归档 SHA-256 | `d5f951f8c54c932070846543dc180eaaac6a0ea3b4892672b2942109d1ac2358`（`verify-native-candidate.py` 核验通过） |
| 签名与 provenance | cosign/sigstore，随构建产物；`scripts/verify-native-candidate.py` 已在开发机核验通过（候选来源验证通过，commit=cebd68c7b2ef12513cba1deed28a71c8c8980db6）；部署时安装器再次校验 |

## 二、旧轮次归零证据

- 2026-12-08 12:20:21–12:26:20 CST，执行器 `control-probes/g5-cleanup-tool.sh`
  （隔离副本验证 run `20261208T121536Z-433394`），run `20261208T122021Z-879756`，
  删除 916,593 行夹具（2026-12-08 更正，见执行包 §十二）；独立归零复核 12:26:28 CST 全部为 0，身份 1 保留。
- 恢复锚点 `g5-cleanup-20261208-anchor/tgm-cleanup-20261208.dump`，
  SHA-256 `3781d2c8d08943514c85509aa64a09b5755ccbcc53cbffed42ddfe4b262fb125`。
- 旧轮次结论 fail（P99 6435s），T-0003 已关闭；G5 仍 `not-ready`。
- 详情见 `docs/plan/evidence/G5-cleanup-execution-package-20261208.md` §十一。

## 三、当前部署与回滚

- 当前运行二进制：候选 `0.1.0-candidate.47139630594.1.790d771eabde`
 （源码 `790d771eabde`，2026-12-04 部署，**不含** PR #179 修复）。
- 回滚制品：同一版本，仍保留在 Rocky
  `~/.local/opt/tgm/candidates/0.1.0-candidate.47139630594.1.790d771eabde/`；
  回滚即把 `~/.local/bin/tgm` 符号链接指回该版本并重启六角色。
- 部署工具：`scripts/install-native.sh --user --candidate --accept-candidate`
  （只做签名、校验、复制，不执行迁移、不启动服务）；安装后核对实际进程
  二进制，不用文件路径或符号链接代替运行版本核对。

## 四、短测（先于长测）

- 20–30 分钟，独立合成夹具（`reapply-fixture.sh` 重建两租户各 500 订阅，
  共 1,000 订阅）+ 本地 SQL 投递桩（`stub.sql`），零 Telegram 外呼。
- 用 `loadtest.sh` 小总量（约 3,000 事件，2.4/秒）确认分段速率、积压回落、
  计数对账和日志；短测夹具清理归零后才进入长测。
- 若积压持续增长、校验不一致或 §六停止条件触发，不进入长测。
- 清理工具 `g5-cleanup-tool.sh` 绑定旧轮次精确范围（事件 id
  107239–307238、身份 14/15），**不能**直接清理新轮次；短测/长测清理前须按
  新轮次实测范围（事件 id、message_date、身份、订阅 id）生成新版工具并在
  隔离副本验证。

## 五、正式长测

- 复用上一轮批准的合成负载与零 Telegram 外呼边界：`launch-v3.sh`，
  TOTAL 200,000，RATE_TENTHS 24（2.4/秒），BATCH 5，两租户均分。
- 判据：1,000 活跃订阅、20 万事件日、端到端 P99 < 10s；不提速缩短取证。
- 注入约 23.1 小时；验签、短测、排空、归档和清理另计，窗口至少预留一天，
  覆盖收尾。时钟起止与 SQL 桩覆盖边界在执行时记录。

## 六、监控阈值与停止条件

- 沿用原授权的服务重启、数据库连接、备份、对象边界和联系人条件。
- 新增分段深度与最老年龄观测：待扇出（unfanned）、待规则处理
  （unprocessed）、待桩确认的深度与最老年龄；待规则处理积压持续增长时
  按预先获批的触发阈值停注入并保留证据。
- 监控：独立只读连接全程采样文件系统、WAL 归档、备份状态、锁等待；
  磁盘、WAL 保留与备份恢复链执行前核验，避免再次耗尽磁盘
  （上一轮 WAL 归档 685 段/11GB 写满 17GB 根分区）。
- 超限或脚本退出不得自动视为排空、授权删除或验收通过；正式裁决前核对
  完整样本、判据与清理归零；未确认前 G5 保持 `not-ready`。

## 七、逐项批准清单

| # | 项 | 批准人 / 时间 |
|---|---|---|
| 1 | 候选标签、归档 SHA-256、签名与 provenance 已核验 | Kevin，2026-12-08 12:46 CST |
| 2 | 部署前备份点已取并校验 | Kevin，2026-12-08 12:54 CST（SHA `c39ca4ba…`，637 项） |
| 3 | 部署范围与回滚制品（790d771eabde）已确认 | Kevin，2026-12-08 13:11 CST |
| 4 | 六角色重启与实际进程二进制已核对 | Kevin，2026-12-08 13:11 CST（/proc exe 全部指向新候选） |
| 5 | 短测 20–30 分钟通过，夹具已清理归零 | Kevin，2026-12-08 13:36 CST（见 §九） |
| 6 | 长测维护窗口（≥1 天，覆盖收尾）已批准 | fei，2026-12-08 12:35 CST（“继续下一步 修复版在 Rocky 的长测”） |
| 7 | 监控阈值与停止条件（§六）已确认 | fei，2026-12-08 12:35 CST（同上） |
| 8 | 停止与回滚联系人：维护人 WTFGEDelphia | fei |

## 八、部署与短测执行记录（2026-12-08）

- 部署前备份点：`g5-retest-20261208-anchor/tgm-retest-20261208.dump`，
  SHA-256 `c39ca4bafd0a288f11338ad3359c9980158689a71b76cd2fb5e7d251de629289`，
  307,336 字节，`pg_restore -l` 637 项，12:54 CST 取。
- 候选资产已传 Rocky `~/tgm-candidate.47987868920/`，SHA256SUMS 全过，
  `verify-native-candidate.py` 在 Rocky 侧再次核验通过（同上 SHA-256）。
- 隔离安装：`install-native.sh --user --candidate --accept-candidate`，
  预检通过，安装至
  `~/.local/opt/tgm/candidates/0.1.0-candidate.47987868920.1.cebd68c7b2ef/`，
  未自动切换符号链接（候选模式设计如此）。
- 切换：服务停着时原子切换 `~/.local/bin/tgm` 至新候选；二进制 SHA-256
  `a1fa47f089d5890376014f2012187257519f62f19d31f7f439cb60799154afeb`，
  与包内 `bin/tgm` 一致。旧候选
  `0.1.0-candidate.47139630594.1.790d771eabde` 保留在原位，可回滚。
- 六角色 13:11 CST 全部启动，ActiveState=active，SubState=running，
  NRestarts=0；`/proc/<pid>/exe` 六个进程全部指向新候选二进制；
  app_user 连接 15 个 idle。
- 短测夹具重建（`reapply-fixture.sh`）：订阅 1,000（id 5001–6000），
  规则 11/12，关键词 14/15，目标频道 14/15，夹具身份 16/17；
  事件表空，`canonical_events_id_seq` 上次值为 307238。
- 短测启动 13:12:31 CST：`loadtest.sh` TOTAL=3000，RATE 2.4/秒，
  BATCH=5，桩身份 t1=16/t2=17；另起 `monitor-while-run.sh` 采样。
  未起 `finish.sh`（其自动清理用旧 `cleanup.sql`，不得用于新轮次）。

## 九、短测结果与长测启动（2026-12-08）

- 短测：3,000 事件 @ 2.4/秒，注入 1,250 秒整；排空第 1 轮即
  unfanned=0、unprocessed=0、open=0、done=3,000。
  延迟 n=3000，p50 1.526s、p95 2.243s、**p99 2.568s**、max 2.944s，
  判据 P99 < 10s 通过；dead/pending/sending/failed 全部为 0。
  （空库短测只验证连通与基本行为；旧轮次退化出现在 3–8 万行规模，
  真正证明须看长测。）
- 短测清理：新工具 `control-probes/g5-cleanup-tool-round2.sh`
  （SHA-256 `f6dc56c5f13fcc602296bc0a5dd35620cebd27078d01e87932b2547ef4885b39`），
  范围按短测实测（事件 id 307239–310238，身份 16/17，订阅 5001–6000）。
  先在隔离副本验证（锚点 SHA `9c5f1aa6…`，run `20261208T133545Z-497442`），
  再在 Rocky 执行（run `20261208T133631Z-1124268`），共 16,010 行，
  独立归零复核 13:36:49 CST 全部为 0，身份 1 保留；`VACUUM (ANALYZE)` 已做。
- 长测误启动一次：13:37:09 CST 用 `launch-v3.sh` 启动后发现短测夹具已清、
  未重建，桩身份解析为 1/2，65 个事件已注入；已立即停掉全部进程，
  删除 65 个孤儿事件（id 310239–310303，无下游引用），表归零后重建夹具。
- 长测正式启动 13:38:30 CST：`loadtest.sh` TOTAL=200000，RATE 2.4/秒，
  BATCH=5，桩身份 t1=18/t2=19；另起 `monitor-while-run.sh` 采样。
  未起 `finish.sh`（其自动清理用旧 `cleanup.sql`，不得用于新轮次；
  收尾由人工按新工具执行）。预计注入约 23.1 小时，约 12 月 9 日 12:45 CST
  完成注入，之后排空、统计、清理归零。
- 长测夹具：订阅 1,000（id 6001–7000），规则 13/14，关键词 16/17，
  目标频道 16/17，夹具身份 18/19；事件序列自 310304 起。
