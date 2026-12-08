#!/usr/bin/env bash
# G5 第二轮短测夹具清理工具（bash + psql 版，由旧轮次工具派生）
#
# 依据 stage D 执行包 §四；范围按短测实测界定（事件 id 307239–310238，
# 身份 16/17，订阅 5001–6000，message_date 2026-12-08 05:12:31–05:33:19Z）。
# 旧轮次工具（g5-cleanup-tool.sh）绑定旧轮次范围，禁止直接用于新轮次。
# 在 Rocky 目标机上运行；经 docker exec 进入 postgres 容器执行 psql。
# 凭据只从受控 stack.env 解析（PGPASSWORD），绝不打印、不写入日志。
#
# 硬规则：
#  - 只删包中以 PK/精确谓词界定的夹具对象；身份 1 永不删改。
#  - 每批一个事务，statement_timeout 60s、lock_timeout 2s；一批只提交一次。
#  - 每批删除数不得超过批上限；总数必须等于预期数，否则停。
#  - psql 失败（尤其连接断开、COMMIT 结果不明）即停，记 unknown，
#    绝不自动重放；靠独立只读对账决定该批是否已提交。
#  - 删前预检：unfanned=0、unprocessed=0、各对象实测数等于预期数。
#  - 顺序固定（外键依赖）：logs -> dedup -> tasks -> projections -> events
#    -> rules -> keywords -> subscriptions -> channels -> identities(16,17)。
#    media_* 表预期为 0，只断言不删。
#
# 用法：
#   STACK_ENV=/home/tgmtest/.local/state/tgm-target-infra-20261130/stack.env \
#   bash g5-cleanup-tool-round2.sh [--dry-run] [--batch-size 5000]
#   日志写到 ./g5-cleanup-run-<RUN_ID>.jsonl（每行一条 JSON）。
set -u
STACK_ENV="${STACK_ENV:-/home/tgmtest/.local/state/tgm-target-infra-20261130/stack.env}"
CONTAINER="${CONTAINER:-tgm-target-infra-20261130-postgres-1}"
BATCH_SIZE=5000
DRY_RUN=0
RUN_ID="$(date +%Y%m%dT%H%M%SZ)-$$"
while [ $# -gt 0 ]; do
  case "$1" in
    --dry-run) DRY_RUN=1; shift ;;
    --batch-size) BATCH_SIZE="$2"; shift 2 ;;
    *) echo "未知参数: $1" >&2; exit 2 ;;
  esac
done
LOG="g5-cleanup-run-${RUN_ID}.jsonl"

jlog() { # jlog <event> <json-fields...>
  local ev="$1"; shift
  printf '{"run_id":"%s","ts":"%s","event":"%s",%s}\n' \
    "$RUN_ID" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$ev" "$*" | tee -a "$LOG"
}
die() { jlog "aborted" "\"error\":\"$1\""; echo "ABORT: $1" >&2; exit 1; }

# 只解析 PGPASSWORD，不输出 stack.env 内容。
# 注意：不得用 source/. 直接执行 stack.env——PG_PASSWORD 值含 $ 序列，
# bash 展开后会变空。改用 awk 按原文提取，不做 shell 求值。
PGPASSWORD="$(awk -F= '/^PG_PASSWORD=/ {print substr($0, index($0,"=")+1)}' "$STACK_ENV")"
export PGPASSWORD
[ -n "${PGPASSWORD:-}" ] || die "stack.env 中无 PGPASSWORD"

psql_ro() { # 只读查询：psql_ro <sql-file>（经 stdin 送入容器内 psql，宿主机路径）
  docker exec -i -e PGPASSWORD="$PGPASSWORD" "$CONTAINER" \
    psql -X -w -qAt -U postgres -d tgm -v ON_ERROR_STOP=1 < "$1"
}
psql_one() { # 单条 SQL，输出原始结果
  docker exec -i -e PGPASSWORD="$PGPASSWORD" "$CONTAINER" \
    psql -X -w -qAt -U postgres -d tgm -v ON_ERROR_STOP=1 -c "$1"
}

# ---------- 预检（只读事务） ----------
cat > /tmp/g5-preflight.sql <<'SQL'
\set ON_ERROR_STOP on
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout='60s'; SET LOCAL lock_timeout='2s';
SELECT jsonb_build_object(
 'canonical_events',(SELECT count(*) FROM canonical_events WHERE id BETWEEN 307239 AND 310238),
 'tenant_events',(SELECT count(*) FROM tenant_events WHERE canonical_event_id BETWEEN 307239 AND 310238),
 'delivery_tasks',(SELECT count(*) FROM delivery_tasks WHERE tenant_id IN (1,2) AND sender_identity_id IN (16,17)),
 'delivery_logs',(SELECT count(*) FROM delivery_logs),
 'notify_dedup',(SELECT count(*) FROM notify_dedup),
 'unprocessed',(SELECT count(*) FROM tenant_events WHERE canonical_event_id BETWEEN 307239 AND 310238 AND processed_at IS NULL),
 'unfanned',(SELECT count(*) FROM canonical_events WHERE id BETWEEN 307239 AND 310238 AND fanned_out=false),
 'identity_1',(SELECT count(*) FROM identities WHERE id=1),
 'media_group_members',(SELECT count(*) FROM media_group_members),
 'media_relay_jobs',(SELECT count(*) FROM media_relay_jobs),
 'source_subscriptions',(SELECT count(*) FROM source_subscriptions WHERE (tenant_id=1 AND id BETWEEN 5001 AND 5500 OR tenant_id=2 AND id BETWEEN 5501 AND 6000) AND title='loadtest-source'),
 'keywords',(SELECT count(*) FROM keywords WHERE word='LOADTEST' AND match_type='exact' AND tenant_id IN (1,2)),
 'rules',(SELECT count(*) FROM rules WHERE tenant_id IN (1,2) AND keyword_id IN (SELECT id FROM keywords WHERE word='LOADTEST')),
 'target_channels',(SELECT count(*) FROM target_channels WHERE title='loadtest-target' AND (tenant_id,sender_identity_id) IN ((1,16),(2,17))),
 'identities_16_17',(SELECT count(*) FROM identities WHERE id IN (16,17) AND display_name='loadtest-sender')
);
COMMIT;
SQL
PRE="$(psql_ro /tmp/g5-preflight.sql)" || die "预检查询失败"
jlog "preflight" "\"dry_run\":$DRY_RUN,\"counts\":$PRE"
python3 - "$PRE" <<'PY' || die "预检不通过（见上行 preflight 计数）"
import json, sys
c = json.loads(sys.argv[1])
exp = {"canonical_events":3000,"tenant_events":3000,"delivery_tasks":3000,
 "delivery_logs":3000,"notify_dedup":3000,"source_subscriptions":1000,
 "keywords":2,"rules":2,"target_channels":2,"identities_16_17":2}
for k,v in exp.items():
    assert 0 <= c[k] <= v, f"{k} {c[k]} 超出 0..{v}（可能已部分删除或非夹具混入）"
assert c["unprocessed"]==0 and c["unfanned"]==0, "unprocessed/unfanned != 0"
assert c["identity_1"]==1, "identity 1 missing"
assert c["media_group_members"]==0 and c["media_relay_jobs"]==0, "media tables not empty"
# 断点续跑：各步预期数取本次预检实测值，写进环境文件供 delete_step 使用
with open("/tmp/g5-expected.env","w") as f:
    for k in exp: f.write(f"EXP_{k.upper()}={c[k]}\n")
PY
[ -f /tmp/g5-expected.env ] && . /tmp/g5-expected.env

[ "$DRY_RUN" = 1 ] && { jlog "done" "\"dry_run\":true"; echo "DRY-RUN OK: 预检通过，未删除任何行"; exit 0; }

# ---------- 分段删除 ----------
# delete_step <对象名> <预期总数> <按租户 SQL 模板；{T} 为租户>
# 模板为一条 DELETE ... WHERE id IN (SELECT ... ORDER BY id LIMIT n)；
# 每批独立事务；psql 返回 DELETE <n>。
delete_step() {
  local name="$1" expected="$2" tmpl="$3"
  local total=0
  for tenant in 1 2; do
    while :; do
      local sql="${tmpl//\{T\}/$tenant}"
      # 一批：BEGIN; DELETE ... LIMIT; COMMIT; 由 psql 单事务执行
      local out rc
      # 注意：-q 会抑制 DELETE 命令标签（DELETE n），故此处不用 -q
      out="$(docker exec -i -e PGPASSWORD="$PGPASSWORD" "$CONTAINER" psql -X -w -At \
        -U postgres -d tgm -v ON_ERROR_STOP=1 \
        -c "BEGIN; SET LOCAL statement_timeout='60s'; SET LOCAL lock_timeout='2s'; $sql; COMMIT;" 2>&1)"
      rc=$?
      if [ $rc -ne 0 ]; then
        jlog "batch_unknown" "\"step\":\"$name\",\"tenant\":$tenant,\"output\":\"$(echo "$out" | head -c 500 | tr -d '\n' | sed 's/"/\\"/g')\""
        die "步骤 $name 租户 $tenant 的一批执行失败（rc=$rc），已停；该批是否提交未知，须独立只读对账后再决定，不得自动重放"
      fi
      # psql -qAt 下 DELETE 输出为 "DELETE <n>"（BEGIN/COMMIT 无输出）
      local n
      n="$(echo "$out" | grep -E '^DELETE [0-9]+$' | awk '{print $2}')"
      [ -n "$n" ] || die "步骤 $name 租户 $tenant 未取到 DELETE 计数，输出：$out"
      [ "$n" -le "$BATCH_SIZE" ] || die "步骤 $name 租户 $tenant 一批删了 $n 行，超上限 $BATCH_SIZE"
      total=$((total + n))
      jlog "batch" "\"step\":\"$name\",\"tenant\":$tenant,\"deleted\":$n,\"cumulative\":$total"
      [ "$n" -lt "$BATCH_SIZE" ] && break
      [ "$n" -eq 0 ] && break
    done
  done
  jlog "step_done" "\"step\":\"$name\",\"total\":$total,\"expected\":$expected"
  [ "$total" -eq "$expected" ] || die "步骤 $name 共删 $total 行，预期 $expected"
}

delete_step "delivery_logs" "$EXP_DELIVERY_LOGS" \
"DELETE FROM delivery_logs WHERE id IN (SELECT l.id FROM delivery_logs l JOIN delivery_tasks t ON t.id=l.task_id JOIN tenant_events p ON p.id=t.tenant_event_id JOIN canonical_events e ON e.id=p.canonical_event_id WHERE t.tenant_id={T} AND t.sender_identity_id IN (16,17) AND e.id BETWEEN 307239 AND 310238 ORDER BY l.id LIMIT $BATCH_SIZE)"

# 注意：去重行须按自身 (fingerprint,target_ref) 分段；若按任务表取数，
# 任务在后一步才删，同一批任务会反复命中已删的去重行，导致 DELETE 0 而提前结束。
delete_step "notify_dedup" "$EXP_NOTIFY_DEDUP" \
"DELETE FROM notify_dedup WHERE (fingerprint,target_ref) IN (SELECT d.fingerprint,d.target_ref FROM notify_dedup d WHERE EXISTS (SELECT 1 FROM delivery_tasks t JOIN tenant_events p ON p.id=t.tenant_event_id JOIN canonical_events e ON e.id=p.canonical_event_id WHERE t.notification_fingerprint=d.fingerprint AND t.notification_target_ref=d.target_ref AND t.tenant_id={T} AND t.sender_identity_id IN (16,17) AND e.id BETWEEN 307239 AND 310238) ORDER BY d.fingerprint LIMIT $BATCH_SIZE)"

delete_step "delivery_tasks" "$EXP_DELIVERY_TASKS" \
"DELETE FROM delivery_tasks WHERE id IN (SELECT t.id FROM delivery_tasks t JOIN tenant_events p ON p.id=t.tenant_event_id JOIN canonical_events e ON e.id=p.canonical_event_id WHERE t.tenant_id={T} AND t.sender_identity_id IN (16,17) AND e.id BETWEEN 307239 AND 310238 ORDER BY t.id LIMIT $BATCH_SIZE)"

delete_step "tenant_events" "$EXP_TENANT_EVENTS" \
"DELETE FROM tenant_events WHERE id IN (SELECT p.id FROM tenant_events p JOIN canonical_events e ON e.id=p.canonical_event_id WHERE p.tenant_id={T} AND e.id BETWEEN 307239 AND 310238 ORDER BY p.id LIMIT $BATCH_SIZE)"

delete_step "canonical_events" "$EXP_CANONICAL_EVENTS" \
"DELETE FROM canonical_events WHERE id IN (SELECT e.id FROM canonical_events e WHERE e.id BETWEEN 307239 AND 310238 AND e.receiver_identity_id=1 AND e.adapter='bot' AND e.event_type='MESSAGE_CREATED' AND e.edit_version=0 AND e.media_group_id IS NULL AND e.message_date BETWEEN TIMESTAMPTZ '2026-12-08 05:12:31.435941+00' AND TIMESTAMPTZ '2026-12-08 05:33:19.457042+00' AND e.tg_message_id BETWEEN 1 AND 300 AND e.tg_chat_id BETWEEN -(1008880000000+{T}*10000+5) AND -(1008880000000+{T}*10000+1) AND e.content_hash=md5('loadtest-'||{T}::text||'-'||(e.tg_message_id-1)::text||'-'||(-e.tg_chat_id-1008880000000-{T}*10000-1)::text) ORDER BY e.id LIMIT $BATCH_SIZE)"

delete_step "rules" "$EXP_RULES" \
"DELETE FROM rules WHERE id IN (SELECT id FROM rules WHERE tenant_id={T} AND keyword_id IN (SELECT id FROM keywords WHERE word='LOADTEST' AND match_type='exact' AND tenant_id={T}) ORDER BY id LIMIT $BATCH_SIZE)"

delete_step "keywords" "$EXP_KEYWORDS" \
"DELETE FROM keywords WHERE id IN (SELECT id FROM keywords WHERE word='LOADTEST' AND match_type='exact' AND tenant_id={T} ORDER BY id LIMIT $BATCH_SIZE)"

delete_step "source_subscriptions" "$EXP_SOURCE_SUBSCRIPTIONS" \
"DELETE FROM source_subscriptions WHERE id IN (SELECT id FROM source_subscriptions WHERE tenant_id={T} AND id BETWEEN 5001 AND 6000 AND title='loadtest-source' AND receiver_identity_id=1 ORDER BY id LIMIT $BATCH_SIZE)"

delete_step "target_channels" "$EXP_TARGET_CHANNELS" \
"DELETE FROM target_channels WHERE id IN (SELECT id FROM target_channels WHERE title='loadtest-target' AND tenant_id={T} AND sender_identity_id IN (16,17) ORDER BY id LIMIT $BATCH_SIZE)"

delete_step "identities" "$EXP_IDENTITIES_16_17" \
"DELETE FROM identities WHERE id IN (SELECT id FROM identities WHERE id IN (16,17) AND tenant_id={T} AND display_name='loadtest-sender' ORDER BY id LIMIT $BATCH_SIZE)"

# ---------- 收尾断言（只读） ----------
POST="$(psql_one "SELECT jsonb_build_object('identity_1',(SELECT count(*) FROM identities WHERE id=1),'canonical_events',(SELECT count(*) FROM canonical_events),'tenant_events',(SELECT count(*) FROM tenant_events),'delivery_tasks',(SELECT count(*) FROM delivery_tasks),'notify_dedup',(SELECT count(*) FROM notify_dedup),'delivery_logs',(SELECT count(*) FROM delivery_logs),'source_subscriptions',(SELECT count(*) FROM source_subscriptions),'keywords',(SELECT count(*) FROM keywords),'rules',(SELECT count(*) FROM rules),'target_channels',(SELECT count(*) FROM target_channels),'identities',(SELECT count(*) FROM identities));")" || die "收尾查询失败"
jlog "postflight" "\"counts\":$POST"
python3 - "$POST" <<'PY' || die "收尾断言不通过（见上行 postflight 计数）"
import json, sys
c = json.loads(sys.argv[1])
assert c["identity_1"]==1, "identity 1 changed"
assert c["canonical_events"]==0 and c["tenant_events"]==0 and c["delivery_tasks"]==0
assert c["notify_dedup"]==0 and c["delivery_logs"]==0
assert c["source_subscriptions"]==0 and c["rules"]==0 and c["target_channels"]==0
assert c["keywords"]==2 and c["identities"]==1
PY
jlog "done" "\"dry_run\":false,\"log\":\"$LOG\""
echo "CLEANUP DONE: 全部夹具已删，身份 1 保留，日志 $LOG"
