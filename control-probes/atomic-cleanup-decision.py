#!/usr/bin/env python3
import json
import subprocess
import time
import uuid


CONTAINER = "tgm-g5-atomic-decision-20261207"
DATABASE = "g5_atomic_isolated"
IMAGE_ID = "sha256:b0f9560a2de083e2cc7382e75f808c7381a32852a7ec49117deedb300e552b24"
TASK_LABEL = "g5-atomic-decision"


def docker(*arguments, check=True):
    return subprocess.run(["docker", *arguments], check=check, capture_output=True, text=True)


def psql(sql, check=True):
    return docker("exec", "-i", CONTAINER, "psql", "-X", "-qAt", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", DATABASE, "-c", sql, check=check).stdout.strip()


def verify_container():
    text = docker("inspect", CONTAINER, "--format", "{{.Id}} {{.Image}} {{.HostConfig.NetworkMode}} {{index .Config.Labels \"tgm.task\"}}").stdout.strip()
    fields = text.split()
    if len(fields) != 4 or fields[1] != IMAGE_ID or fields[2] != "none" or fields[3] != TASK_LABEL:
        raise RuntimeError("unexpected isolated container identity: " + text)


def worker(sql):
    return subprocess.Popen(["docker", "exec", CONTAINER, "psql", "-X", "-qAt", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", DATABASE, "-c", sql], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)


def scalar(sql):
    return psql(sql).strip()


def main():
    verify_container()
    marker = "g5-atomic-synthetic-" + uuid.uuid4().hex
    psql("CREATE TABLE probe_identity(marker text primary key); INSERT INTO probe_identity VALUES ('" + marker + "');")
    actual = scalar("SELECT current_database() || ':' || current_setting('server_version_num') || ':' || marker FROM probe_identity;")
    if actual != DATABASE + ":170011:" + marker:
        raise RuntimeError("database marker mismatch")
    psql("CREATE TABLE authz(id integer primary key, enabled boolean not null); CREATE TABLE objects(id integer primary key, batch_id text not null); CREATE TABLE completions(batch_id text primary key); CREATE TABLE health(id integer primary key, healthy boolean not null, observed_at timestamptz not null);")
    psql("INSERT INTO authz VALUES (1,true); INSERT INTO objects VALUES (1,'pre-revoke'),(2,'concurrent'),(3,'rollback'),(4,'stale-health'); INSERT INTO health VALUES (1,true,clock_timestamp());")

    reject_sql = "BEGIN; DO $$ BEGIN IF NOT (SELECT enabled FROM authz WHERE id=1 FOR UPDATE) THEN RAISE EXCEPTION 'authorization revoked'; END IF; DELETE FROM objects WHERE batch_id='pre-revoke'; INSERT INTO completions VALUES ('pre-revoke'); END $$; COMMIT;"
    psql("UPDATE authz SET enabled=false WHERE id=1;")
    rejected = docker("exec", CONTAINER, "psql", "-X", "-qAt", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", DATABASE, "-c", reject_sql, check=False)
    if rejected.returncode == 0:
        raise AssertionError("pre-revoked authorization unexpectedly allowed cleanup")
    if scalar("SELECT count(*) FROM objects WHERE batch_id='pre-revoke';") != "1" or scalar("SELECT count(*) FROM completions WHERE batch_id='pre-revoke';") != "0":
        raise AssertionError("pre-revoked cleanup changed rows")
    psql("UPDATE authz SET enabled=true WHERE id=1;")

    concurrent_sql = "BEGIN; DO $$ BEGIN IF NOT (SELECT enabled FROM authz WHERE id=1 FOR UPDATE) THEN RAISE EXCEPTION 'authorization revoked'; END IF; END $$; SELECT pg_sleep(1.5); DELETE FROM objects WHERE batch_id='concurrent'; INSERT INTO completions VALUES ('concurrent'); COMMIT;"
    purge = worker(concurrent_sql)
    time.sleep(0.3)
    revoke_started = time.monotonic()
    revoke = worker("UPDATE authz SET enabled=false WHERE id=1;")
    purge_out, purge_err = purge.communicate(timeout=10)
    revoke_out, revoke_err = revoke.communicate(timeout=10)
    revoke_wait = time.monotonic() - revoke_started
    if purge.returncode != 0 or revoke.returncode != 0:
        raise RuntimeError("concurrent transaction failed: " + purge_err + revoke_err)
    concurrent_state = scalar("SELECT (SELECT count(*) FROM objects WHERE batch_id='concurrent') || ':' || (SELECT count(*) FROM completions WHERE batch_id='concurrent') || ':' || (SELECT enabled::text FROM authz WHERE id=1);")
    if concurrent_state != "0:1:false" or revoke_wait < 0.8:
        raise AssertionError("authorization lock did not serialize purge and revocation: " + concurrent_state)

    psql("UPDATE authz SET enabled=true WHERE id=1;")
    rollback_sql = "BEGIN; DO $$ BEGIN IF NOT (SELECT enabled FROM authz WHERE id=1 FOR UPDATE) THEN RAISE EXCEPTION 'authorization revoked'; END IF; END $$; DELETE FROM objects WHERE batch_id='rollback'; INSERT INTO completions VALUES ('rollback'); ROLLBACK;"
    psql(rollback_sql)
    if scalar("SELECT count(*) FROM objects WHERE batch_id='rollback';") != "1" or scalar("SELECT count(*) FROM completions WHERE batch_id='rollback';") != "0":
        raise AssertionError("rollback did not revert cleanup and completion atomically")

    psql("UPDATE authz SET enabled=true WHERE id=1; UPDATE health SET healthy=true, observed_at=clock_timestamp() WHERE id=1;")
    stale_sql = "BEGIN; DO $$ BEGIN IF NOT (SELECT enabled FROM authz WHERE id=1 FOR UPDATE) THEN RAISE EXCEPTION 'authorization revoked'; END IF; IF NOT (SELECT healthy AND observed_at > clock_timestamp() - interval '5 seconds' FROM health WHERE id=1) THEN RAISE EXCEPTION 'health stale'; END IF; END $$; SELECT pg_sleep(1.5); DELETE FROM objects WHERE batch_id='stale-health'; INSERT INTO completions VALUES ('stale-health'); COMMIT;"
    stale_worker = worker(stale_sql)
    time.sleep(0.3)
    monitor = worker("UPDATE health SET healthy=false, observed_at=clock_timestamp() WHERE id=1;")
    stale_out, stale_err = stale_worker.communicate(timeout=10)
    monitor_out, monitor_err = monitor.communicate(timeout=10)
    if stale_worker.returncode != 0 or monitor.returncode != 0:
        raise RuntimeError("health-sample concurrency probe failed: " + stale_err + monitor_err)
    stale_state = scalar("SELECT (SELECT count(*) FROM objects WHERE batch_id='stale-health') || ':' || (SELECT count(*) FROM completions WHERE batch_id='stale-health') || ':' || (SELECT healthy::text FROM health WHERE id=1);")
    if stale_state != "0:1:false":
        raise AssertionError("expected stale health snapshot race was not reproduced: " + stale_state)

    result = {
        "database": DATABASE,
        "container": CONTAINER,
        "result": "pass",
        "authorization": {
            "revoked_before_transaction": "rejected_without_deletion",
            "concurrent_revoke": "serialized_after_atomic_batch_commit",
            "rollback": "deletion_and_completion_both_rolled_back",
        },
        "health": "counterexample_reproduced: cached healthy sample was invalidated during transaction, but cleanup committed",
        "concurrent_revoke_wait_seconds": round(revoke_wait, 3),
        "limitations": [
            "synthetic PostgreSQL feasibility probe, not production code or authorization",
            "database can serialize authorization revocation when both use the same locked row",
            "external monitoring state cannot be guaranteed fresh through commit by a prior sample",
            "production role, RLS, function, migration, and audit design not changed",
        ],
    }
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
