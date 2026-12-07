#!/usr/bin/env python3
import json
import os
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path


CONTAINER = "tgm-g5-supervisor-v3-recheck-20261207"
DATABASE = "g5_isolated"
MARKER = "g5-supervisor-v3-synthetic-only"
IMAGE_ID = "sha256:b0f9560a2de083e2cc7382e75f808c7381a32852a7ec49117deedb300e552b24"
CHILDREN = []


def spawn(arguments):
    process = subprocess.Popen(arguments)
    CHILDREN.append(process)
    return process


def reap_children():
    for process in CHILDREN:
        if process.poll() is None:
            process.terminate()
    for process in CHILDREN:
        if process.poll() is None:
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=3)


def psql(sql):
    result = subprocess.run(
        ["docker", "exec", CONTAINER, "psql", "-X", "-qAt", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", DATABASE, "-c", sql],
        check=True,
        capture_output=True,
        text=True,
        timeout=20,
    )
    return result.stdout.strip()


def verify_container():
    result = subprocess.run(
        ["docker", "inspect", CONTAINER, "--format", "{{.Id}} {{.Image}} {{.HostConfig.NetworkMode}} {{index .Config.Labels \"tgm.task\"}}"],
        check=True,
        capture_output=True,
        text=True,
        timeout=10,
    ).stdout.strip()
    fields = result.split()
    if len(fields) != 4 or fields[1] != IMAGE_ID or fields[2] != "none" or fields[3] != "g5-supervisor-v3-recheck":
        raise SystemExit("refusing unexpected test container identity: " + result)


def psql_must_fail(sql):
    result = subprocess.run(
        ["docker", "exec", CONTAINER, "psql", "-X", "-qAt", "-v", "ON_ERROR_STOP=1", "-v", "VERBOSITY=verbose", "-U", "postgres", "-d", DATABASE, "-c", sql],
        capture_output=True,
        text=True,
        timeout=20,
    )
    if result.returncode == 0 or "23505" not in result.stderr:
        raise AssertionError("expected duplicate batch to fail with SQLSTATE 23505")


def atomic_json(path, value):
    path = Path(path)
    temporary = path.with_suffix(".tmp")
    with temporary.open("w", encoding="utf-8") as output:
        json.dump(value, output, sort_keys=True)
        output.flush()
        os.fsync(output.fileno())
    os.replace(temporary, path)
    directory = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)


def reconciliation_matches(database_count, operator_count):
    return database_count == operator_count


def child_supervisor(socket_path, run_id, batch_id):
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(socket_path)
    os.chmod(socket_path, 0o600)
    server.listen(1)
    connection, _ = server.accept()
    request = json.loads(connection.recv(4096))
    if request != {"run_id": run_id, "batch_id": batch_id, "phase": "before_commit"}:
        connection.sendall(b'{"decision":"deny"}')
        return
    connection.sendall(json.dumps({"decision": "permit", "run_id": run_id, "batch_id": batch_id, "nonce": os.urandom(16).hex()}).encode())
    connection.settimeout(10)
    connection.recv(1)
    connection.close()
    server.close()


def child_executor(socket_path, run_id, batch_id, ready_path, proceed_path):
    client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    deadline = time.monotonic() + 10
    while True:
        try:
            client.connect(socket_path)
            break
        except FileNotFoundError:
            if time.monotonic() > deadline:
                raise
            time.sleep(0.02)
    client.sendall(json.dumps({"run_id": run_id, "batch_id": batch_id, "phase": "before_commit"}).encode())
    permit = json.loads(client.recv(4096))
    if permit.get("decision") != "permit" or permit.get("run_id") != run_id or permit.get("batch_id") != batch_id:
        raise RuntimeError("permit rejected")
    atomic_json(ready_path, {"executor_pid": os.getpid(), "permit": permit})
    while not Path(proceed_path).exists():
        time.sleep(0.01)
    client.close()
    psql("insert into supervisor_probe_rows(batch_id, payload) values ('" + batch_id + "', 'synthetic');")


def child_bound_supervisor(socket_path, run_id, batch_id, expected_pid):
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(socket_path)
    os.chmod(socket_path, 0o600)
    server.listen(4)
    while True:
        connection, _ = server.accept()
        peer_pid = struct.unpack("3i", connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i")))[0]
        request = json.loads(connection.recv(4096))
        permitted = peer_pid == expected_pid and request == {"run_id": run_id, "batch_id": batch_id, "phase": "continuation"}
        response = {"decision": "permit" if permitted else "deny", "run_id": run_id, "batch_id": batch_id, "peer_pid": peer_pid}
        connection.sendall(json.dumps(response).encode())
        connection.close()
        if permitted:
            break
    server.close()


def connect_when_ready(socket_path):
    client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    deadline = time.monotonic() + 10
    while True:
        try:
            client.connect(socket_path)
            return client
        except (FileNotFoundError, ConnectionRefusedError):
            if time.monotonic() > deadline:
                raise
            time.sleep(0.02)


def child_bound_executor(socket_path, run_id, batch_id, ready_path, insert_row, go_path):
    atomic_json(ready_path, {"pid": os.getpid(), "state": "waiting"})
    while not Path(go_path).exists():
        time.sleep(0.01)
    client = connect_when_ready(socket_path)
    client.sendall(json.dumps({"run_id": run_id, "batch_id": batch_id, "phase": "continuation"}).encode())
    response = json.loads(client.recv(4096))
    client.close()
    atomic_json(ready_path, {"pid": os.getpid(), "decision": response["decision"]})
    if response["decision"] == "permit" and insert_row:
        psql("insert into supervisor_probe_rows(batch_id, payload) values ('" + batch_id + "', 'continuation');")


def main():
    verify_container()
    psql("create table if not exists supervisor_probe_identity (marker text primary key); insert into supervisor_probe_identity(marker) values ('" + MARKER + "') on conflict do nothing;")
    identity = psql("select current_database() || ':' || current_setting('server_version_num') || ':' || marker from supervisor_probe_identity;")
    if identity != DATABASE + ":170011:" + MARKER:
        raise SystemExit("refusing unexpected isolated database identity: " + identity)
    psql("drop table if exists supervisor_probe_rows; create table supervisor_probe_rows (id bigserial primary key, batch_id text not null unique, payload text not null);")

    with tempfile.TemporaryDirectory(prefix="tgm-supervisor-v3-") as directory:
        root = Path(directory)
        socket_path = str(root / "permit.sock")
        ready_path = str(root / "executor-ready.json")
        proceed_path = root / "proceed"
        journal_path = root / "journal.json"
        run_id = os.urandom(16).hex()
        batch_id = "batch-permit-race"
        supervisor = spawn([sys.executable, __file__, "supervisor", socket_path, run_id, batch_id])
        executor = spawn([sys.executable, __file__, "executor", socket_path, run_id, batch_id, ready_path, str(proceed_path)])
        deadline = time.monotonic() + 10
        while not Path(ready_path).exists():
            if executor.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError("executor did not obtain permit")
            time.sleep(0.01)
        state = json.loads(Path(ready_path).read_text(encoding="utf-8"))
        atomic_json(journal_path, {"run_id": run_id, "batch_id": batch_id, "state": "permit_issued", "executor_pid": state["executor_pid"], "reconcile_required": False})
        if supervisor.poll() is not None:
            raise AssertionError("supervisor exited before the planned fault injection")
        supervisor.kill()
        supervisor.wait(timeout=5)
        if supervisor.returncode != -signal.SIGKILL:
            raise AssertionError("supervisor was not killed by the planned SIGKILL")
        proceed_path.touch()
        executor.wait(timeout=10)
        count = int(psql("select count(*) from supervisor_probe_rows where batch_id='" + batch_id + "';"))
        if executor.returncode != 0 or count != 1:
            raise AssertionError("expected the post-permit supervisor-death race to commit exactly one synthetic row")
        atomic_json(journal_path, {"run_id": run_id, "batch_id": batch_id, "state": "unknown", "executor_pid": state["executor_pid"], "db_observed_count": count, "reconcile_required": True})

        prior_run = json.loads(journal_path.read_text(encoding="utf-8"))
        if prior_run["state"] != "unknown" or not prior_run["reconcile_required"]:
            raise AssertionError("unknown commit state was not persisted")
        next_run_id = os.urandom(16).hex()
        if next_run_id == prior_run["run_id"]:
            raise AssertionError("new test run id unexpectedly reused")
        observed_count = int(psql("select count(*) from supervisor_probe_rows where batch_id='" + batch_id + "';"))
        if observed_count != 1:
            raise AssertionError("database reconciliation did not observe the committed batch")
        psql_must_fail("insert into supervisor_probe_rows(batch_id, payload) values ('" + batch_id + "', 'replay');")
        if reconciliation_matches(observed_count, observed_count - 1):
            raise AssertionError("mismatching operator reconciliation must be rejected")
        if not reconciliation_matches(observed_count, observed_count):
            raise AssertionError("matching operator reconciliation was rejected")

        continuation_batch = "batch-manual-continuation"
        continuation_socket = str(root / "continuation.sock")
        wrong_ready = str(root / "wrong-ready.json")
        correct_ready = str(root / "correct-ready.json")
        correct_go = root / "correct-go"
        correct_executor = spawn([sys.executable, __file__, "bound-executor", continuation_socket, next_run_id, continuation_batch, correct_ready, "true", str(correct_go)])
        designated_pid = correct_executor.pid
        ready_deadline = time.monotonic() + 10
        while not Path(correct_ready).exists():
            if correct_executor.poll() is not None or time.monotonic() > ready_deadline:
                raise RuntimeError("designated executor did not enter waiting state")
            time.sleep(0.01)
        supervisor = spawn([sys.executable, __file__, "bound-supervisor", continuation_socket, next_run_id, continuation_batch, str(designated_pid)])
        wrong_executor = spawn([sys.executable, __file__, "bound-executor", continuation_socket, next_run_id, continuation_batch, wrong_ready, "false", str(root / "wrong-go")])
        (root / "wrong-go").touch()
        wrong_executor.wait(timeout=10)
        wrong_result = json.loads(Path(wrong_ready).read_text(encoding="utf-8"))
        if wrong_result["decision"] != "deny":
            raise AssertionError("wrong executor unexpectedly accepted reconciliation")
        correct_go.touch()
        correct_executor.wait(timeout=10)
        supervisor.wait(timeout=10)
        correct_result = json.loads(Path(correct_ready).read_text(encoding="utf-8"))
        if correct_result["decision"] != "permit" or correct_result["pid"] != designated_pid:
            raise AssertionError("designated executor did not receive PID-bound continuation permit")
        continuation_count = int(psql("select count(*) from supervisor_probe_rows where batch_id='" + continuation_batch + "';"))
        if continuation_count != 1:
            raise AssertionError("designated executor did not perform exactly one continuation")
        reconcile = {"state": "reconciled", "prior_run_id": run_id, "batch_id": batch_id, "observed_count": observed_count, "operator_count": observed_count, "next_executor_pid": designated_pid, "automatic_replay": False, "continuation_batch": continuation_batch, "continuation_count": continuation_count}
        if reconcile["observed_count"] != reconcile["operator_count"]:
            raise AssertionError("operator observation mismatch")
        atomic_json(journal_path, reconcile)
        resumed = json.loads(journal_path.read_text(encoding="utf-8"))
        if resumed["automatic_replay"] or resumed["next_executor_pid"] != designated_pid:
            raise AssertionError("reconciliation did not bind continuation to the designated executor")
        if resumed["observed_count"] != resumed["operator_count"]:
            raise AssertionError("persisted reconciliation counts do not match")
        if int(psql("select count(*) from supervisor_probe_rows where batch_id='" + batch_id + "';")) != 1:
            raise AssertionError("reconciliation unexpectedly replayed the batch")

        print(json.dumps({"database": DATABASE, "container": CONTAINER, "result": "pass", "case": "supervisor killed after real permit; executor committed synthetic row; unknown persisted; duplicate replay rejected by unique batch key; wrong executor denied by SO_PEERCRED; designated PID performed one continuation", "committed_rows": observed_count, "continuation_rows": continuation_count, "designated_executor_pid": designated_pid, "limitations": ["synthetic protocol probe, not production controller", "operator confirmation is simulated", "journal persistence across supervisor process restart not tested", "no authenticated or replicated durable journal", "permit-to-COMMIT race is reproduced, not eliminated"]}, sort_keys=True))


if __name__ == "__main__":
    try:
        if len(sys.argv) > 1 and sys.argv[1] == "supervisor":
            child_supervisor(sys.argv[2], sys.argv[3], sys.argv[4])
        elif len(sys.argv) > 1 and sys.argv[1] == "executor":
            child_executor(sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6])
        elif len(sys.argv) > 1 and sys.argv[1] == "bound-supervisor":
            child_bound_supervisor(sys.argv[2], sys.argv[3], sys.argv[4], int(sys.argv[5]))
        elif len(sys.argv) > 1 and sys.argv[1] == "bound-executor":
            child_bound_executor(sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6] == "true", sys.argv[7])
        else:
            main()
    finally:
        reap_children()
