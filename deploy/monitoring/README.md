# 登记生产系统指标告警栈（G5 门槛第二项）

本目录是登记生产系统（`172.20.44.131`）指标告警栈的唯一定义处，
2026-12-04 随 G5 收口清单第二项（告警阈值与外部回执）部署。

## 组件与端口（全部仅回环）

| 组件 | 端口 | 作用 |
|---|---|---|
| TGM control-plane `/metrics`（应用自带） | `127.0.0.1:9090` | 三个核心指标的唯一来源 |
| Prometheus | `127.0.0.1:9091` | 抓取 `9090`，评估告警规则 |
| Alertmanager | `127.0.0.1:9093` | 接收 Prometheus 告警，转发 webhook |
| 回执接收服务（`receipt/receipt.py`） | `127.0.0.1:9095` | 记录告警投递回执到 `~/.local/state/tgm-alert-receipt/receipts.jsonl` |

所有组件只绑定回环地址，不对外网、不对租户暴露；webhook 目标是
`http://127.0.0.1:9095/alerts`，不产生任何站外调用。本栈不引入
Telegram 外呼、不访问 KMS/S3/Redis。

## 告警规则与判据

`rules/tgm-alerts.yml` 逐条对应 `docs/design/ops/01-上线就绪与运维.md`
§3.1 的三个初始阈值：采集延迟 P99 > 60s 持续 5 分钟、按租户的投递
失败率 > 5%（指标本身是应用内 1 小时滚动窗口口径，规则侧只加
15 分钟稳定性 `for`）、队列深度 > 10000 持续 10 分钟。阈值是初始值，
真实流量出现后按分布调整时，改规则文件并在此登记版本。

第四条 `TgmMetricsScrapeDown` 是抓取目标自监控（`up==0` 持续 2 分钟），
不属于 §3.1 业务阈值，用于发现指标端点本身消失。

`ops/01` §2.1 的「备份连续失败 2 次即告警」不在本栈：该告警由备份
脚本的事件文件（`prestage` 栈 `events.jsonl` 路径）承担，两个平面
不合并。

## 部署位置

目标机 `~/.local/opt/tgm-alerting/`（与本目录逐文件一致），
compose 工程名 `tgm-alerting-20261204`；回执服务为
`~/.config/systemd/user/tgm-alert-receipt.service`（unit 模板见
`receipt/tgm-alert-receipt.service.example`）。
