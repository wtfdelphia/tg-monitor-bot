#!/usr/bin/env python3
import json
import subprocess
import time
import uuid


IMAGE = "sha256:b0f9560a2de083e2cc7382e75f808c7381a32852a7ec49117deedb300e552b24"
DATABASE = "g5_boundary_synthetic"


def command(arguments, *, check=True, timeout=30):
    return subprocess.run(arguments, capture_output=True, text=True, check=check, timeout=timeout)


def main():
    run_id = uuid.uuid4().hex
    name = "tgm-g5-boundary-" + run_id[:12]
    label = "g5-boundary-" + run_id
    container_id = None
    result = {"run_id": run_id, "cases": {}}

    def sql(statement, *, check=True):
        return command(["docker", "exec", container_id, "psql", "-X", "-qAt", "-w", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", DATABASE, "-c", statement], check=check)

    try:
        image = command(["docker", "image", "inspect", IMAGE, "--format", "{{.Id}}"])
        if image.stdout.strip() != IMAGE:
            raise RuntimeError("local image mismatch")
        started = command(["docker", "run", "--pull=never", "-d", "--rm", "--name", name, "--network", "none", "--label", "tgm.task=" + label, "--tmpfs", "/var/lib/postgresql/data:rw,nosuid,nodev,size=256m", "-e", "POSTGRES_HOST_AUTH_METHOD=trust", IMAGE, "-c", "shared_buffers=32MB", "-c", "unix_socket_permissions=0700"])
        container_id = started.stdout.strip()
        inspection = json.loads(command(["docker", "inspect", container_id]).stdout)[0]
        if (inspection["Id"] != container_id or inspection["Image"] != IMAGE
                or inspection["HostConfig"]["NetworkMode"] != "none"
                or inspection["Config"]["Labels"].get("tgm.task") != label
                or inspection["Mounts"] or inspection["HostConfig"]["PortBindings"]):
            raise RuntimeError("unexpected container identity, mounts or networking")
        deadline = time.monotonic() + 30
        while True:
            startup = command(["docker", "logs", container_id], check=False)
            ready = command(["docker", "exec", container_id, "pg_isready", "-q", "-U", "postgres"], check=False)
            if ready.returncode == 0 and "PostgreSQL init process complete; ready for start up." in startup.stdout:
                break
            if time.monotonic() > deadline:
                raise RuntimeError("isolated database did not become ready")
            time.sleep(0.2)
        command(["docker", "exec", container_id, "createdb", "-U", "postgres", DATABASE])
        marker = uuid.uuid4().hex
        sql("CREATE TABLE probe_marker(value text primary key); INSERT INTO probe_marker VALUES ('" + marker + "');")
        identity = sql("SELECT current_database() || ':' || current_setting('server_version_num') || ':' || value FROM probe_marker;").stdout.strip()
        if identity != DATABASE + ":170011:" + marker:
            raise RuntimeError("database identity mismatch")
        result["container_id"] = container_id
        result["image_id"] = IMAGE
        result["database"] = DATABASE

        sql("CREATE TABLE fixture(id integer primary key, payload text not null); CREATE TABLE completions(batch text primary key, deleted integer not null, checked_at timestamptz not null, expiry timestamptz not null); INSERT INTO fixture VALUES (1,'timeout'),(2,'committed'),(3,'timeout-after-commit'),(4,'expired'),(5,'non-target');")

        timed = sql("SET statement_timeout='300ms'; BEGIN; DELETE FROM fixture WHERE id=1; INSERT INTO completions VALUES ('timeout',1,clock_timestamp(),clock_timestamp()+interval '10 seconds'); SELECT pg_sleep(2); COMMIT;", check=False)
        timeout_state = sql("SELECT (SELECT count(*) FROM fixture WHERE id=1) || ':' || (SELECT count(*) FROM completions WHERE batch='timeout');").stdout.strip()
        if timed.returncode == 0 or "statement timeout" not in timed.stderr or timeout_state != "1:0":
            raise AssertionError("statement timeout did not roll back both changes")
        result["cases"]["statement_timeout"] = {"outcome": "rolled-back", "remaining_fixture": 1, "completion_rows": 0}

        sql("BEGIN; DELETE FROM fixture WHERE id=2; INSERT INTO completions VALUES ('first-committed',1,clock_timestamp(),clock_timestamp()+interval '10 seconds'); COMMIT;")
        later = sql("SET statement_timeout='300ms'; BEGIN; DELETE FROM fixture WHERE id=3; INSERT INTO completions VALUES ('later-timeout',1,clock_timestamp(),clock_timestamp()+interval '10 seconds'); SELECT pg_sleep(2); COMMIT;", check=False)
        partial = sql("SELECT (SELECT count(*) FROM fixture WHERE id=2) || ':' || (SELECT count(*) FROM completions WHERE batch='first-committed') || ':' || (SELECT count(*) FROM fixture WHERE id=3) || ':' || (SELECT count(*) FROM completions WHERE batch='later-timeout');").stdout.strip()
        if later.returncode == 0 or "statement timeout" not in later.stderr or partial != "0:1:1:0":
            raise AssertionError("earlier commit/later rollback state was not preserved")
        result["cases"]["prior_commit_then_timeout"] = {"prior_batch": "committed", "later_batch": "rolled-back", "automatic_retry": False}

        sql("BEGIN; CREATE TEMP TABLE probe_deadline AS SELECT clock_timestamp() AS checked_at, clock_timestamp()+interval '500ms' AS expiry; DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM probe_deadline WHERE expiry > clock_timestamp()) THEN RAISE EXCEPTION 'authorization expired before check'; END IF; END $$; SELECT pg_sleep(1); DELETE FROM fixture WHERE id=4; INSERT INTO completions SELECT 'expired',1,checked_at,expiry FROM probe_deadline; COMMIT;")
        expiry = sql("SELECT (SELECT count(*) FROM fixture WHERE id=4) || ':' || (SELECT count(*) FROM completions WHERE batch='expired' AND expiry < clock_timestamp());").stdout.strip()
        if expiry != "0:1":
            raise AssertionError("expected pre-commit expiry counterexample was not observed")
        if sql("SELECT count(*) FROM fixture WHERE id=5 AND payload='non-target';").stdout.strip() != "1":
            raise AssertionError("non-target synthetic row changed")
        result["cases"]["authorization_expired_before_commit"] = {"outcome": "counterexample-observed", "explanation": "a deadline checked before an operation can expire before commit"}
        result["cases"]["non_target"] = "preserved"
        result["verdict"] = "incomplete-not-production-safe"
        result["limitations"] = ["synthetic data only", "timeout is not proof of supervisor death handling", "no real monitor, backup, roles, RLS, production identity or cleanup SQL", "commit time must not be inferred from a pre-commit timestamp", "does not establish a commit-time expiry guarantee"]
    finally:
        if container_id:
            inspection = json.loads(command(["docker", "inspect", container_id]).stdout)[0]
            if inspection["Id"] != container_id or inspection["Config"]["Labels"].get("tgm.task") != label:
                raise RuntimeError("refusing to remove unrecognized container")
            command(["docker", "rm", "-f", "-v", container_id])
            if command(["docker", "inspect", container_id], check=False).returncode == 0:
                raise RuntimeError("test container was not removed")
            result["container_cleanup"] = "verified-removed"
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
