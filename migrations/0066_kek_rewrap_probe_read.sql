SET ROLE tgm_owner;

DROP POLICY IF EXISTS kek_rewrap_probe_read ON public.target_channels;
CREATE POLICY kek_rewrap_probe_read ON public.target_channels
  FOR SELECT TO kek_rewrap
  USING (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);

RESET ROLE;
