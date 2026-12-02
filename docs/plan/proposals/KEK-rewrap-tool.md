# KEK 存量密文重包工具（local-kms/KMS → OpenBao）

任务 id：`KEK-rewrap-tool`。

状态：维护人于 2026-12-02 批准（「批准 实施」），代码实施已落地。上游 `KEK-selfhosted-compat` §3.1（PR #155）与 §3.2（PR #156）已合入；
本提案是该提案 §七 顺序第 2 步的剩余部分。

## 一、背景与缺口

`KEK-selfhosted-compat` §3.3 已写明：读取路径只接受与运行后端完全相同的 `kek_id`
（`crates/db/src/credentials.rs` 的 `KekMismatch`），当前不支持多 KEK 并存；从
local-kms/KMS 迁移到 OpenBao 前，必须单独实现并批准逐行重包、失败恢复和回滚流程。

登记生产系统（`WP8-PROD-DESIGNATION-20261201-01`）目前经 §3.1 的 endpoint 覆盖以
local-kms 运行四个角色。切换到 §3.2 的 OpenBao 后端时，`identity_secrets` 里的存量
`dek_ciphertext` 仍是旧后端包的（`kek_id` 为 KMS ARN），不重包就解不开、四角色无法
以 `TGM_KEK_BACKEND=openbao` 启动。这是把「非生产级密钥服务」换成正式后端的唯一阻塞。

## 二、现状约束（已核对 `cloud/dev@3efcbb1`）

- 重包**只换 DEK 的包裹层**：`secret_ciphertext`、`nonce`、`bot_session_*`、
  `api_hash_ciphertext` 都用同一个 DEK 加密，DEK 本身不变，无需改写。
  只需 `UPDATE identity_secrets SET dek_ciphertext, kek_id`。
- `KekContext` 按 `(tenant_id, identity_id)` 绑定；重包必须逐行重建同样的上下文，
  因此需要联 `identities` 取 `tenant_id`。
- `identity_secrets` 是丙类表（无 RLS，靠 GRANT；0009 注释），当前只有 `app_user`
  有 DML（0011）。`identities` 有 FORCE RLS，`tenant_isolation` 策略只对 `app_user`。
- spec/05 §七「仅三个组件可解密」：新增维护角色读密文是**有意的、限时的破例**，
  必须在审计断言里登记白名单，不能静默绕过。

## 三、方案

### 3.1 新子命令 `tgm kek-rewrap`

放 `bins/tgm`（与 `KmsKek`/`OpenBaoKek` 同层，不进 `core`）：

- 参数：`--source-backend`/`--target-backend` 及各自的既有环境变量族
  （复用 `build_kek` 的构造，不新造解析）；`--dry-run`（默认）与 `--execute`；
  `--max-rows`、`--approval-ref`（执行模式必填，写入审计记录）。
- 流程（execute）：按租户迭代（`tenants` 无 RLS，先取 id 列表），每个租户单独开启事务
  `set_config('app.tenant_id')` → 选 `kek_id = <source>` 的行 → 旧 KEK unwrap →
  新 KEK wrap → **先用新 KEK 回读验证解得开** → 更新该行。当前租户事务内任一行失败会回滚该租户的全部更新；此前已提交租户保持完成。失败即停；重跑天然续传（只选仍为旧 `kek_id` 的行）。
- dry-run：只统计旧 `kek_id` 行数、逐行验证旧 KEK 可解，不写任何东西。
- 日志只输出计数与 `kek_id` 前缀；密文、DEK、token 一律不出现在输出。

### 3.2 新迁移：`0065_kek_rewrap_role.sql`

形状照 0056（预置角色检查 + 列级 GRANT + 定向策略）：

- `CREATE ROLE kek_rewrap LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION`
  （不存在才建，缺权限则 `RAISE EXCEPTION`，同 0056）。
- `GRANT SELECT (identity_id, dek_ciphertext, kek_id) ON identity_secrets TO kek_rewrap;`
- `GRANT UPDATE (dek_ciphertext, kek_id) ON identity_secrets TO kek_rewrap;`
- `GRANT SELECT (id) ON tenants TO kek_rewrap;`
- `GRANT SELECT (id, tenant_id) ON identities TO kek_rewrap;`
- `CREATE POLICY kek_rewrap_read ON identities FOR SELECT TO kek_rewrap
  USING (tenant_id = current_setting('app.tenant_id')::bigint);`
  —— 不用恒真策略；逐租户迭代时上下文已设。
- 角色不参与成员关系、不拥有对象（与现有维护角色同约束）。

### 3.3 配置面与审计

- `crates/core config.rs` 新增 `check_kek_rewrap`（照 `check_cleanup` 模式）：
  独立连接串变量 `TGM_DB_URL_KEK_REWRAP` 登记进 `known_names` 与维护命令允许集；
  source/target 后端变量按各自后端既有校验走。
- 审计断言：`identity_secrets` 的访问者白名单要登记 `kek_rewrap`（spec/05 §七
  破例的正式记录处），否则 A 系列断言会红——这是本提案获批后的实施内容之一。

## 四、安全边界

- DEK 明文只在进程内，`Secret<[u8;32]>` drop 时 zeroize；不落盘、不进日志。
- 写前必须回读验证；任何一行解不开即整批停止，已完成的行不受影响。
- 本提案**不含生产执行**：工具合入后，生产重包另需一次明确授权
  （范围、窗口、停止联系人），与 G4 扫描授权同级别对待。
- `TGM_KMS_ENDPOINT_INSECURE_ACK` 的撤除是部署动作（重包完成、OpenBao 接管后
  从环境文件移除覆盖），不在代码范围。

## 五、测试计划

- 单测：wrap/unwrap 桩往返；错误 context 拒绝；验证失败不写入；租户事务中断后回滚该租户、保留此前已提交租户并可续跑；续传只处理旧 `kek_id` 行；dry-run 零写入。
- `sqlx::test` 受限角色：以 `kek_rewrap` 等价身份连接，断言只能动
  `dek_ciphertext`/`kek_id` 两列、恒真策略缺位时读不到跨租户行。
- 卡口：`scripts/ai-driver/ai-gates.sh` 全量，含 `audit-rls` 与 double-pass。

## 六、实施记录（2026-12-02）

- `crates/db/src/kek_rewrap.rs`：`run()` 以 `kek_rewrap` 受限角色按租户迭代，
  逐行旧解新包、写前用目标后端回读验证、每租户一事务、`max_rows` 命中即停并置
  `stopped_by_rows`（续传只处理仍为旧 `kek_id` 的行）。密文与身份明细不进返回值。
- `bins/tgm`：新增 `kek-rewrap` 子命令（默认 dry-run，`--execute` 必填
  `--approval-ref`），环境边界经 `check_kek_rewrap` 独立凭据边界校验；
  `build_kek` 重构出 `build_kek_for(profile, backend)` 供 source/target 分别构造。
- 迁移 `0065`（生产与测试两套）：`kek_rewrap` 受限角色 + 列级 GRANT +
  `identities`/`target_channels` 定向策略。触发器链（0025/0053
  `invalidate_identity_target_probes`，SECURITY INVOKER）以本角色身份执行，
  故同步锁定其读 `tenants.status`、更新 `target_channels` 十一个探针列的最小权限。
- 审计 `C18`：锁死 `kek_rewrap` 属性、成员关系、对象所有权、逐列权限、
  恰好两条非恒真定向策略；双遍给 `kek_rewrap` 多授 `identity_secrets.nonce`
  的 SELECT 仅 `C18` 报红。`scripts/audit-double-pass.sh` 已登记。
- 配置面：`TGM_DB_URL_KEK_REWRAP` 登记进 `known_names`；kms 后端沿用
  IMDS 禁用与生产 endpoint 覆盖确认两道护栏（值由调用方收集后传入，纯函数可测）。
- 反向测试 `crates/db/tests/kek_rewrap.rs` 覆盖 REWRAP-1..9（见 eng/03）；跨租户失败后保留此前已提交租户、回滚失败租户并可续跑。
- 静态卡口全绿：`cargo fmt --check`、`cargo clippy --all-targets --all-features
  -- -D warnings`、`audit-rls` 29 条 0 报红。

未做（保持提案 §四 边界）：生产执行、生产环境回包失败恢复与回滚演练、
`TGM_KMS_ENDPOINT_INSECURE_ACK` 的部署侧撤除。生产重包另需独立授权。

## 七、判据出处

ADR-0011、ADR-0012；`docs/design/eng/01-配置与Secret.md` §三；
`docs/design/spec/05-安全与租户隔离.md` §七；
`docs/plan/proposals/KEK-selfhosted-compat.md` §3.3、§七。
