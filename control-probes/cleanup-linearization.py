#!/usr/bin/env python3
import json
import subprocess
import time
import uuid


IMAGE_ID = "sha256:b0f9560a2de083e2cc7382e75f808c7381a32852a7ec49117deedb300e552b24"
DATABASE = "g5_cleanup_boundary_isolated"


def run(arguments, *, check=True, timeout=20):
    return subprocess.run(arguments, check=check, capture_output=True, text=True, timeout=timeout)


def db(container, statement, *, check=True, timeout=15):
    return run(
        ["docker", "exec", container, "psql", "-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1", "-v", "VERBOSITY=verbose", "-U", "postgres", "-d", DATABASE, "-c", statement],
        check=check,
        timeout=timeout,
    )


def expect_rejected(result, explanation):
    if result.returncode == 0 or "P0001" not in result.stderr:
        raise AssertionError(explanation)


def start_db(container, statement, application_name):
    process = subprocess.Popen(
        [
            "docker", "exec", "-e", "PGAPPNAME=" + application_name, container,
            "psql", "-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1",
            "-v", "VERBOSITY=verbose", "-U", "postgres", "-d", DATABASE,
            "-c", statement,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    return process


def wait_for_active_query(container, application_name, process):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        if process.poll() is not None:
            stdout, stderr = process.communicate()
            raise RuntimeError("concurrent batch exited before barrier: " + stdout + stderr)
        active = db(
            container,
            "SELECT count(*) FROM pg_stat_activity WHERE application_name='"
            + application_name
            + "' AND state='active' AND query LIKE '%pg_sleep(4)%';",
        ).stdout.strip()
        if active == "1":
            return
        time.sleep(0.05)
    raise TimeoutError("concurrent batch did not reach its deterministic barrier")


def wait_for_lock_wait(container, application_name, process):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        if process.poll() is not None:
            stdout, stderr = process.communicate()
            raise RuntimeError(
                "revocation exited before waiting on batch lock: returncode="
                + str(process.returncode)
                + " stdout="
                + repr(stdout)
                + " stderr="
                + repr(stderr)
            )
        waiting = db(
            container,
            "SELECT count(*) FROM pg_stat_activity WHERE application_name='"
            + application_name
            + "' AND wait_event_type='Lock' AND query LIKE '%UPDATE control SET %';",
        ).stdout.strip()
        if waiting == "1":
            return
        time.sleep(0.05)
    raise TimeoutError("revocation did not reach the control-row lock barrier")


def declared_tmpfs_only(mounts):
    # Docker reports --tmpfs in HostConfig.Tmpfs, NOT in Mounts: on this
    # host Mounts is [] for a correctly isolated container. Accept [] and
    # also accept exactly one tmpfs mount at the declared destination
    # (other Docker versions list it there). Anything else is rejected.
    if not isinstance(mounts, list):
        return False
    if len(mounts) == 0:
        return True
    if len(mounts) != 1:
        return False
    m = mounts[0]
    return (m.get("Type") == "tmpfs" and m.get("Destination") == "/var/lib/postgresql/data" and m.get("Source") in ("tmpfs", ""))


def main():
    run_id = uuid.uuid4().hex
    name = "tgm-g5-boundary-" + run_id[:12]
    label = "g5-cleanup-boundary-" + run_id
    container = None
    report = {"run_id": run_id, "database": DATABASE, "cases": {}}
    try:
        image_id = run(["docker", "image", "inspect", IMAGE_ID, "--format", "{{.Id}}"])
        if image_id.stdout.strip() != IMAGE_ID:
            raise RuntimeError("local PostgreSQL image ID mismatch")
        container = run([
            "docker", "run", "--pull=never", "-d", "--rm", "--name", name,
            "--network", "none", "--label", "tgm.task=" + label,
            "--tmpfs", "/var/lib/postgresql/data:rw,nosuid,nodev,size=256m",
            "-e", "POSTGRES_HOST_AUTH_METHOD=trust", IMAGE_ID,
            "-c", "shared_buffers=32MB", "-c", "unix_socket_permissions=0700",
        ]).stdout.strip()
        expected_tmpfs = {"/var/lib/postgresql/data": "rw,nosuid,nodev,size=256m"}
        identity = json.loads(run(["docker", "inspect", container]).stdout)[0]
        if (identity["Id"] != container or identity["Image"] != IMAGE_ID
                or identity["HostConfig"]["NetworkMode"] != "none"
                or identity["Config"]["Labels"].get("tgm.task") != label
                or not declared_tmpfs_only(identity["Mounts"])
                or identity["HostConfig"].get("Tmpfs") != expected_tmpfs
                or identity["HostConfig"]["PortBindings"]):
            raise RuntimeError("unexpected isolation container identity")

        deadline = time.monotonic() + 30
        while True:
            logs = run(["docker", "logs", container]).stdout
            ready = run(["docker", "exec", container, "pg_isready", "-q", "-U", "postgres"], check=False)
            if ready.returncode == 0 and "PostgreSQL init process complete; ready for start up." in logs:
                break
            if time.monotonic() >= deadline:
                raise TimeoutError("isolated PostgreSQL initialization timeout")
            time.sleep(0.2)
        run(["docker", "exec", container, "createdb", "-U", "postgres", DATABASE])

        marker = "g5-cleanup-boundary-" + run_id
        db(container, "CREATE TABLE identity_marker(value text); INSERT INTO identity_marker VALUES ('" + marker + "');")
        observed = db(container, "SELECT current_database()||':'||current_setting('server_version_num')||':'||value FROM identity_marker;").stdout.strip()
        if observed != DATABASE + ":170011:" + marker:
            raise AssertionError("isolated database marker mismatch")

        db(container, "CREATE TABLE control(id integer primary key, enabled boolean not null, expires_at timestamptz not null, stopped boolean not null); CREATE TABLE health(id integer primary key, healthy boolean not null, sampled_at timestamptz not null); CREATE TABLE objects(id integer primary key, batch text not null); CREATE TABLE completions(batch text primary key, deleted_count integer not null); CREATE TABLE admissions(batch text primary key); INSERT INTO control VALUES(1,true,clock_timestamp()+interval '1 day',false); INSERT INTO health VALUES(1,true,clock_timestamp()); INSERT INTO objects VALUES(1,'normal'),(2,'revoked'),(3,'expired'),(4,'unhealthy'),(5,'timeout'),(6,'unknown-commit'),(7,'unknown-rollback'),(8,'non-target'),(9,'admitted-after-stop'),(10,'next-after-stop'),(11,'health-stop-after-admission'),(12,'next-after-health-stop');")

        db(container, "BEGIN; DO $$ BEGIN IF NOT (SELECT enabled AND expires_at>clock_timestamp() FROM control WHERE id=1 FOR UPDATE) THEN RAISE EXCEPTION 'authorization rejected'; END IF; END $$; DELETE FROM objects WHERE batch='normal'; INSERT INTO completions VALUES('normal',1); COMMIT;")
        if db(container, "SELECT (SELECT count(*) FROM objects WHERE batch='normal')||':'||(SELECT deleted_count FROM completions WHERE batch='normal');").stdout.strip() != "0:1":
            raise AssertionError("normal batch and completion marker were not committed together")
        report["cases"]["normal_commit"] = "object_and_completion_committed_together"

        db(container, "UPDATE control SET enabled=false WHERE id=1;")
        revoked = db(container, "BEGIN; DO $$ BEGIN IF NOT (SELECT enabled AND expires_at>clock_timestamp() FROM control WHERE id=1 FOR UPDATE) THEN RAISE EXCEPTION 'authorization revoked'; END IF; END $$; DELETE FROM objects WHERE batch='revoked'; INSERT INTO completions VALUES('revoked',1); COMMIT;", check=False)
        expect_rejected(revoked, "revoked authorization was accepted")
        if db(container, "SELECT (SELECT count(*) FROM objects WHERE batch='revoked')||':'||(SELECT count(*) FROM completions WHERE batch='revoked');").stdout.strip() != "1:0":
            raise AssertionError("revoked batch changed data")
        report["cases"]["revoked_before_admission"] = "rejected_without_changes"

        db(container, "UPDATE control SET enabled=true,expires_at=clock_timestamp()-interval '1 second' WHERE id=1;")
        expired = db(container, "BEGIN; DO $$ BEGIN IF NOT (SELECT enabled AND expires_at>clock_timestamp() FROM control WHERE id=1 FOR UPDATE) THEN RAISE EXCEPTION 'authorization expired'; END IF; END $$; DELETE FROM objects WHERE batch='expired'; INSERT INTO completions VALUES('expired',1); COMMIT;", check=False)
        expect_rejected(expired, "expired authorization was accepted at admission")
        if db(container, "SELECT (SELECT count(*) FROM objects WHERE batch='expired')||':'||(SELECT count(*) FROM completions WHERE batch='expired');").stdout.strip() != "1:0":
            raise AssertionError("expired batch changed data")
        report["cases"]["expired_before_admission"] = "rejected_without_changes"

        db(container, "UPDATE control SET expires_at=clock_timestamp()+interval '1 day' WHERE id=1; UPDATE health SET healthy=false,sampled_at=clock_timestamp() WHERE id=1;")
        unhealthy = db(container, "BEGIN; DO $$ BEGIN IF NOT (SELECT healthy AND sampled_at>clock_timestamp()-interval '5 seconds' FROM health WHERE id=1) THEN RAISE EXCEPTION 'health rejected'; END IF; END $$; DELETE FROM objects WHERE batch='unhealthy'; INSERT INTO completions VALUES('unhealthy',1); COMMIT;", check=False)
        expect_rejected(unhealthy, "unhealthy sample was accepted before admission")
        if db(container, "SELECT (SELECT count(*) FROM objects WHERE batch='unhealthy')||':'||(SELECT count(*) FROM completions WHERE batch='unhealthy');").stdout.strip() != "1:0":
            raise AssertionError("unhealthy batch changed data")
        report["cases"]["unhealthy_before_admission"] = "rejected_without_changes"

        application_name = "g5-batch-" + run_id[:12]
        batch_process = start_db(
            container,
            "BEGIN; DO $$ DECLARE control_row control%ROWTYPE; BEGIN SELECT * INTO control_row FROM control WHERE id=1 FOR UPDATE; IF NOT control_row.enabled OR control_row.stopped OR control_row.expires_at<=clock_timestamp() THEN RAISE EXCEPTION 'admission rejected'; END IF; INSERT INTO admissions VALUES('admitted-after-stop'); END $$; DELETE FROM objects WHERE batch='admitted-after-stop'; INSERT INTO completions VALUES('admitted-after-stop',1); SELECT pg_sleep(4); COMMIT;",
            application_name,
        )
        revocation_process = None
        try:
            wait_for_active_query(container, application_name, batch_process)
            revocation_application = "g5-revoke-" + run_id[:12]
            revocation_process = start_db(
                container,
                "UPDATE control SET enabled=false,stopped=true WHERE id=1;",
                revocation_application,
            )
            wait_for_lock_wait(container, revocation_application, revocation_process)
            if batch_process.poll() is not None:
                stdout, stderr = batch_process.communicate()
                raise AssertionError("admitted batch did not remain in flight after revocation arrived: " + stdout + stderr)
            stdout, stderr = batch_process.communicate(timeout=10)
            if batch_process.returncode != 0:
                raise RuntimeError("admitted batch failed after revocation arrived: " + stdout + stderr)
            revoke_stdout, revoke_stderr = revocation_process.communicate(timeout=10)
            if revocation_process.returncode != 0:
                raise RuntimeError("revocation failed after batch commit: " + revoke_stdout + revoke_stderr)
        finally:
            if batch_process.poll() is None:
                batch_process.kill()
                batch_process.communicate()
            if revocation_process and revocation_process.poll() is None:
                revocation_process.kill()
                revocation_process.communicate()
        admitted_after_stop = db(
            container,
            "SELECT (SELECT count(*) FROM objects WHERE batch='admitted-after-stop')||':'||"
            "(SELECT deleted_count FROM completions WHERE batch='admitted-after-stop')||':'||"
            "(SELECT count(*) FROM admissions WHERE batch='admitted-after-stop');",
        ).stdout.strip()
        if admitted_after_stop != "0:1:1":
            raise AssertionError("admitted batch did not commit exactly once after stop signal")
        next_batch = db(
            container,
            "BEGIN; DO $$ BEGIN IF NOT (SELECT enabled AND NOT stopped AND expires_at>clock_timestamp() FROM control WHERE id=1 FOR UPDATE) THEN RAISE EXCEPTION 'stop signal blocks next admission'; END IF; INSERT INTO admissions VALUES('next-after-stop'); END $$; DELETE FROM objects WHERE batch='next-after-stop'; INSERT INTO completions VALUES('next-after-stop',1); COMMIT;",
            check=False,
        )
        expect_rejected(next_batch, "new batch was admitted after the stop signal")
        next_batch_state = db(
            container,
            "SELECT (SELECT count(*) FROM objects WHERE batch='next-after-stop')||':'||"
            "(SELECT count(*) FROM completions WHERE batch='next-after-stop')||':'||"
            "(SELECT count(*) FROM admissions WHERE batch='next-after-stop');",
        ).stdout.strip()
        if next_batch_state != "1:0:0":
            raise AssertionError("next batch changed data or left an admission after stop")
        report["cases"]["stop_after_admission"] = {
            "revocation": "waited_on_batch_control_lock_then_committed",
            "admitted_batch": "committed_once_after_revocation_request",
            "next_batch": "rejected_without_changes",
        }

        db(container, "UPDATE control SET enabled=true,stopped=false WHERE id=1; UPDATE health SET healthy=true,sampled_at=clock_timestamp() WHERE id=1;")
        health_batch_process = start_db(
            container,
            "BEGIN; DO $$ DECLARE control_row control%ROWTYPE; BEGIN SELECT * INTO control_row FROM control WHERE id=1 FOR UPDATE; IF NOT control_row.enabled OR control_row.stopped OR control_row.expires_at<=clock_timestamp() OR NOT (SELECT healthy FROM health WHERE id=1) THEN RAISE EXCEPTION 'admission rejected'; END IF; INSERT INTO admissions VALUES('health-stop-after-admission'); END $$; DELETE FROM objects WHERE batch='health-stop-after-admission'; INSERT INTO completions VALUES('health-stop-after-admission',1); SELECT pg_sleep(4); COMMIT;",
            "g5-health-batch-" + run_id[:10],
        )
        try:
            wait_for_active_query(container, "g5-health-batch-" + run_id[:10], health_batch_process)
            health_stop_application = "g5-health-stop-" + run_id[:10]
            health_stop_process = start_db(
                container,
                "BEGIN; UPDATE control SET stopped=true WHERE id=1; UPDATE health SET healthy=false,sampled_at=clock_timestamp() WHERE id=1; COMMIT;",
                health_stop_application,
            )
            wait_for_lock_wait(container, health_stop_application, health_stop_process)
            stdout, stderr = health_batch_process.communicate(timeout=10)
            if health_batch_process.returncode != 0:
                raise RuntimeError("admitted batch failed after health stop signal: " + stdout + stderr)
            stop_stdout, stop_stderr = health_stop_process.communicate(timeout=10)
            if health_stop_process.returncode != 0:
                raise RuntimeError("health stop failed after batch commit: " + stop_stdout + stop_stderr)
        finally:
            if health_batch_process.poll() is None:
                health_batch_process.kill()
                health_batch_process.communicate()
            if "health_stop_process" in locals() and health_stop_process.poll() is None:
                health_stop_process.kill()
                health_stop_process.communicate()
        health_batch_state = db(
            container,
            "SELECT (SELECT count(*) FROM objects WHERE batch='health-stop-after-admission')||':'||"
            "(SELECT deleted_count FROM completions WHERE batch='health-stop-after-admission')||':'||"
            "(SELECT count(*) FROM admissions WHERE batch='health-stop-after-admission');",
        ).stdout.strip()
        if health_batch_state != "0:1:1":
            raise AssertionError("health-stop batch did not commit exactly once")
        next_health_batch = db(
            container,
            "BEGIN; DO $$ DECLARE control_row control%ROWTYPE; BEGIN SELECT * INTO control_row FROM control WHERE id=1 FOR UPDATE; IF NOT control_row.enabled OR control_row.stopped OR control_row.expires_at<=clock_timestamp() THEN RAISE EXCEPTION 'health stop blocks next admission'; END IF; INSERT INTO admissions VALUES('next-after-health-stop'); END $$; DELETE FROM objects WHERE batch='next-after-health-stop'; INSERT INTO completions VALUES('next-after-health-stop',1); COMMIT;",
            check=False,
        )
        expect_rejected(next_health_batch, "new batch was admitted after health stop")
        if db(container, "SELECT (SELECT count(*) FROM objects WHERE batch='next-after-health-stop')||':'||(SELECT count(*) FROM completions WHERE batch='next-after-health-stop')||':'||(SELECT count(*) FROM admissions WHERE batch='next-after-health-stop');").stdout.strip() != "1:0:0":
            raise AssertionError("next batch changed data after health stop")
        report["cases"]["health_stop_after_admission"] = {
            "admitted_batch": "committed_once_after_health_signal",
            "next_batch": "rejected_without_changes",
        }

        db(container, "UPDATE health SET healthy=true,sampled_at=clock_timestamp() WHERE id=1;")
        timeout = db(container, "BEGIN; DELETE FROM objects WHERE batch='timeout'; INSERT INTO completions VALUES('timeout',1); SET LOCAL statement_timeout='200ms'; SELECT pg_sleep(1); COMMIT;", check=False)
        if timeout.returncode == 0 or "57014" not in timeout.stderr:
            raise AssertionError("statement timeout was not observed")
        if db(container, "SELECT (SELECT count(*) FROM objects WHERE batch='timeout')||':'||(SELECT count(*) FROM completions WHERE batch='timeout');").stdout.strip() != "1:0":
            raise AssertionError("statement timeout did not roll back object and completion")
        report["cases"]["statement_timeout"] = "current_transaction_rolled_back"

        db(container, "BEGIN; DELETE FROM objects WHERE batch='unknown-commit'; INSERT INTO completions VALUES('unknown-commit',1); COMMIT;")
        committed = db(container, "SELECT (SELECT count(*) FROM objects WHERE batch='unknown-commit')||':'||(SELECT count(*) FROM completions WHERE batch='unknown-commit');").stdout.strip()
        db(container, "BEGIN; DELETE FROM objects WHERE batch='unknown-rollback'; INSERT INTO completions VALUES('unknown-rollback',1); ROLLBACK;")
        rolled_back = db(container, "SELECT (SELECT count(*) FROM objects WHERE batch='unknown-rollback')||':'||(SELECT count(*) FROM completions WHERE batch='unknown-rollback');").stdout.strip()
        if committed != "0:1" or rolled_back != "1:0":
            raise AssertionError("synthetic unknown-result states mismatch")
        report["cases"]["unknown_result_states"] = {"commit": committed, "rollback": rolled_back, "automatic_replay": False}
        report["cases"]["not_tested"] = ["deadline expiry during transaction", "lost commit response and independent reconciliation", "production application/controller integration"]
        report["verdict"] = "synthetic_stop_after_admission_boundary_passed_production_integration_unproven"
        report["limitations"] = ["synthetic PostgreSQL control and object tables", "concurrent worker represented by one isolated psql process", "no production schema code role or service changed", "no Rocky access"]
    finally:
        if container:
            details = json.loads(run(["docker", "inspect", container]).stdout)[0]
            if (details["Id"] != container or details["Config"]["Labels"].get("tgm.task") != label
                    or details["HostConfig"]["NetworkMode"] != "none"
                    or details["HostConfig"]["PortBindings"]):
                raise RuntimeError("refusing cleanup of unrecognized test container")
            if not declared_tmpfs_only(details["Mounts"]):
                report["container_cleanup_mounts_warning"] = "mounts deviated from declared tmpfs; container still removed"
            run(["docker", "rm", "-f", "-v", container])
            if run(["docker", "inspect", container], check=False).returncode == 0:
                raise RuntimeError("test container remains after cleanup")
            report["container_cleanup"] = "verified"
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    main()
