-- KEK 存量密文重包角色（提案 docs/plan/proposals/KEK-rewrap-tool.md §3.2）。
-- identity_secrets 是丙类表（0009 注释）：无 RLS，隔离靠 GRANT。重包只换 DEK 的
-- 包裹层，所以只授两列的 SELECT/UPDATE；读 identities 取租户归属走定向策略，
-- 不给恒真。spec/05 §七 「仅三个组件可解密」的限时维护破例在 C18 登记。
--
-- 触发器链：0025 的 target_probe_credential_changed 在凭据任何一列变化时把该
-- 身份的目标探针置为下一代。SECURITY INVOKER 语义下它以 kek_rewrap 身份执行，
-- 因此本角色还需要触发器链的最小权限：读 tenants.status、更新 target_channels
-- 的十一个探针列。重包后强制重新探测是有意的安全语义（换绑后重新验证目标）。
-- 生产角色由本迁移创建，不设置口令；生产口令由运行环境单独注入，
-- `krpw` 只在 scripts/init/01-roles.sql 供本地测试（同 0056 的形状）。
DO $$
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'kek_rewrap') THEN
    IF NOT EXISTS (
      SELECT 1 FROM pg_roles
       WHERE rolname = current_user AND (rolsuper OR rolcreaterole)
    ) THEN
      RAISE EXCEPTION 'kek_rewrap role must be pre-provisioned';
    END IF;
    CREATE ROLE kek_rewrap LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
  END IF;
  EXECUTE format('GRANT CONNECT ON DATABASE %I TO kek_rewrap', current_database());
END
$$;

SET ROLE tgm_owner;

GRANT USAGE ON SCHEMA public TO kek_rewrap;
REVOKE CREATE ON SCHEMA public FROM kek_rewrap;

-- 迭代租户列表只需要主键
GRANT SELECT (id) ON public.tenants TO kek_rewrap;
-- 重建加密上下文需要 (tenant_id, identity_id)；定向策略在下方
GRANT SELECT (id, tenant_id) ON public.identities TO kek_rewrap;
-- 重包只触及 DEK 包裹层：读旧密文，写新密文与 kek_id。
-- secret_ciphertext / nonce / bot_session_* / api_hash_ciphertext 一律不授
GRANT SELECT (identity_id, dek_ciphertext, kek_id) ON public.identity_secrets TO kek_rewrap;
GRANT UPDATE (dek_ciphertext, kek_id) ON public.identity_secrets TO kek_rewrap;
-- 触发器链（invalidate_identity_target_probes，SECURITY INVOKER）：
-- tenants.status 判停与 target_channels 探针代次推进
GRANT SELECT (id, status) ON public.tenants TO kek_rewrap;
GRANT SELECT (tenant_id, sender_identity_id, probe_generation) ON public.target_channels TO kek_rewrap;
GRANT UPDATE (probe_generation, probe_state, probe_attempts, probe_due_at, probe_token,
              probe_expires_at, probe_error_code, can_send, checked_at, content_protected,
              bot_role) ON public.target_channels TO kek_rewrap;

-- NULLIF 形状同 0056 的 tenant_purge_finalizer：上下文未设时比较为 NULL，
-- 一行都读不到（fail-closed），而不是报错中断事务
DROP POLICY IF EXISTS kek_rewrap_read ON public.identities;
CREATE POLICY kek_rewrap_read ON public.identities
  FOR SELECT TO kek_rewrap
  USING (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);

-- 触发器的 UPDATE 需要 FOR UPDATE 策略（FOR SELECT 不覆盖 UPDATE 的行可见性）
DROP POLICY IF EXISTS kek_rewrap_probe_invalidate ON public.target_channels;
CREATE POLICY kek_rewrap_probe_invalidate ON public.target_channels
  FOR UPDATE TO kek_rewrap
  USING (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint)
  WITH CHECK (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);

RESET ROLE;
