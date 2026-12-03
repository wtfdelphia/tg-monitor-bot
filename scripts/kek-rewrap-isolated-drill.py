#!/usr/bin/env python3
"""在无外网的临时容器内验证 env → OpenBao 的实际重包命令及合成备份恢复。"""

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import signal
import subprocess
import tempfile
import time

from cryptography.hazmat.primitives.ciphers.aead import AESGCM


ROOT = Path(__file__).resolve().parents[1]
POSTGRES = "postgres@sha256:f4c66b820c6f974249089d3d16d86a3698eae11e8746eb6644b2271031e91232"
OPENBAO = "openbao/openbao@sha256:ba4b133eb9586630024e71a617e66f37f29cc3534cdd46a6233e098ceded8dc9"
ROLES_SQL = ROOT / "scripts/init/01-roles.sql"
SAFE_ENV = {"PATH": os.defpath + ":/usr/local/bin"}
SOURCE = "local:env:v1"
TARGET = "openbao:drill-dst:v1"
REPORT = re.compile(rb"scanned=(\d+) rewrapped=(\d+) stopped_by_rows=(true|false) dry_run=(true|false)")
BAO_ENV = ("BAO_ADDR=https://127.0.0.1:8200", "BAO_CACERT=/drill/ca.crt")


class DrillError(RuntimeError):
    pass


def require(condition, label):
    if not condition:
        raise DrillError(label)


def run(*args, data=None, check=True, timeout=90):
    result = subprocess.run(args, input=data or b"", capture_output=True, env=SAFE_ENV, timeout=timeout)
    if check:
        require(result.returncode == 0, f"{Path(args[0]).name} 退出码 {result.returncode}")
    return result


def docker(*args, **kwargs):
    return run("docker", "--host", "unix:///var/run/docker.sock", *args, **kwargs)


def retry(operation, label):
    deadline = time.monotonic() + 45
    while time.monotonic() < deadline:
        if operation():
            return
        time.sleep(0.3)
    raise DrillError(label)


def b64(value):
    return base64.b64encode(value).decode("ascii")


def make_tls(directory):
    def openssl(*args):
        run("openssl", *args)

    ca_key, ca, leaf_key, leaf, csr, ext = (
        str(directory / filename)
        for filename in ("ca.key", "ca.crt", "server.key", "server.crt", "server.csr", "leaf.ext")
    )
    openssl("req", "-new", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
            "-nodes", "-days", "2", "-subj", "/CN=rewrap-drill-ca", "-keyout", ca_key, "-out", ca,
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    openssl("req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes",
            "-subj", "/CN=rewrap-drill", "-keyout", leaf_key, "-out", csr)
    Path(ext).write_text("basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\n"
                         "extendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1\n", encoding="ascii")
    openssl("x509", "-req", "-days", "1", "-in", csr, "-CA", ca, "-CAkey", ca_key,
            "-set_serial", "1", "-extfile", ext, "-out", leaf)
    openssl("verify", "-purpose", "sslserver", "-verify_ip", "127.0.0.1", "-CAfile", ca, leaf)
    for filename in (ca_key, csr, ext):
        Path(filename).unlink()


class Drill:
    def __init__(self, binary, directory):
        self.binary = binary
        self.directory = directory
        self.reference = f"tgm-rewrap-drill-{secrets.token_hex(6)}"
        self.pg = self.reference + "-pg"
        self.openbao = self.reference + "-bao"
        self.label = f"org.tgm.rewrap-drill={self.reference}"
        self.password = secrets.token_hex(24)
        self.local_key = secrets.token_bytes(32)
        self.token = ""
        self.stage = "setup"

    def step(self, name, operation):
        self.stage = name
        result = operation()
        print(f"{name}=pass", flush=True)
        return result

    def pg_exec(self, *args, **kwargs):
        return docker("exec", "-i", self.pg, *args, **kwargs)

    def sql(self, statement, database="tgm"):
        return self.pg_exec("psql", "-XAtq", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", database,
                            data=statement.encode()).stdout.decode().strip()

    def bao(self, *args, token="", payload=None, check=True):
        return docker("exec", "-i", self.openbao, "env", *BAO_ENV, "sh", "-ec",
                      'IFS= read -r BAO_TOKEN; export BAO_TOKEN; exec bao "$@"', "bao", *args,
                      data=(token + "\n" + (json.dumps(payload) if payload is not None else "")).encode(),
                      check=check, timeout=12)

    def bao_write(self, path, payload, token=""):
        return self.bao("write", "-format=json", path, "-", token=token, payload=payload).stdout

    def unseal(self, share):
        self.bao_write("sys/unseal", {"key": share})
        retry(lambda: self.bao("status", "-format=json", check=False).returncode == 0,
              "OpenBao 解封失败")

    def setup(self):
        os.umask(0o077)
        for image in (POSTGRES, OPENBAO):
            docker("image", "inspect", image)
        make_tls(self.directory)
        (self.directory / "openbao.hcl").write_text(
            'disable_mlock = true\nstorage "inmem" {}\n'
            'listener "tcp" {\n  address = "127.0.0.1:8200"\n'
            '  tls_cert_file = "/drill/server.crt"\n  tls_key_file = "/drill/server.key"\n}\n',
            encoding="ascii",
        )
        docker("run", "--pull=never", "--detach", "--name", self.pg, "--label", self.label,
               "--network", "none", "--tmpfs", "/var/lib/postgresql/data",
               "--env", "POSTGRES_DB=tgm", "--env", "POSTGRES_HOST_AUTH_METHOD=trust", POSTGRES)
        retry(lambda: self.pg_exec("pg_isready", "-h", "127.0.0.1", "-U", "postgres", "-d", "tgm",
                                   check=False).returncode == 0, "隔离 PostgreSQL 未就绪")
        docker("cp", str(self.binary), f"{self.pg}:/tmp/tgm-drill")
        docker("cp", str(self.directory / "ca.crt"), f"{self.pg}:/rewrap-ca.crt")
        self.pg_exec("chown", "0:0", "/rewrap-ca.crt")
        self.sql(ROLES_SQL.read_text(encoding="utf-8"))
        self.sql(f"ALTER ROLE kek_rewrap PASSWORD '{self.password}';")
        self.pg_exec("env", "TGM_DB_URL_OWNER=postgresql://postgres@127.0.0.1/tgm",
                     "/tmp/tgm-drill", "migrate")
        require(self.sql("SELECT success FROM _sqlx_migrations WHERE version=65;") == "t",
                "重包角色迁移 0065 未应用")
        docker("run", "--pull=never", "--detach", "--name", self.openbao, "--label", self.label,
               "--network", f"container:{self.pg}", "--user", f"{os.getuid()}:{os.getgid()}",
               "--volume", f"{self.directory}:/drill:ro,Z", "--entrypoint", "bao", OPENBAO,
               "server", "-config=/drill/openbao.hcl")
        retry(lambda: self.bao("status", "-format=json", check=False).returncode in (0, 2),
              "隔离 OpenBao 未就绪")
        initial = json.loads(self.bao("operator", "init", "-format=json", "-key-shares=1",
                                      "-key-threshold=1").stdout)
        root = initial["root_token"]
        share = initial["unseal_keys_b64"][0]
        self.unseal(share)
        self.bao_write("sys/mounts/transit", {"type": "transit"}, root)
        self.bao_write("transit/keys/drill-dst", {"type": "aes256-gcm96", "derived": True,
                                                "convergent_encryption": False}, root)
        policy = '\n'.join(f'path "transit/{action}/drill-dst" {{ capabilities = ["update"] }}'
                           for action in ("encrypt", "decrypt"))
        self.bao_write("sys/policies/acl/drill", {"policy": policy}, root)
        self.token = json.loads(self.bao_write("auth/token/create", {
            "policies": ["drill"], "no_default_policy": True, "ttl": "20m"
        }, root))["auth"]["client_token"]
        return root, share

    def seed(self):
        fixture = {}
        for tenant_index, size in enumerate((2, 2, 1), start=1):
            tenant = int(self.sql(
                f"INSERT INTO tenants (name,owner_user_id) VALUES ('drill-{tenant_index}',{tenant_index}) RETURNING id;"
            ))
            for identity_index in range(size):
                identity = int(self.sql(
                    f"INSERT INTO identities (kind,tenant_id) VALUES ('bot',{tenant}) RETURNING id;"
                ))
                identity_bytes = identity.to_bytes(8, "big")
                dek = secrets.token_bytes(32)
                nonce, wrap_nonce = secrets.token_bytes(12), secrets.token_bytes(12)
                plaintext = f"synthetic-{tenant_index}-{identity_index}".encode()
                sealed = AESGCM(dek).encrypt(nonce, plaintext, b"tgm:identity_secrets:secret:v1:" + identity_bytes)
                aad = b"tgm:kek:v1:" + tenant.to_bytes(8, "big") + identity_bytes
                wrapped = wrap_nonce + AESGCM(self.local_key).encrypt(wrap_nonce, dek, aad)
                self.sql(
                    "INSERT INTO identity_secrets (identity_id,secret_ciphertext,nonce,dek_ciphertext,kek_id) "
                    f"VALUES ({identity},decode('{sealed.hex()}','hex'),decode('{nonce.hex()}','hex'),"
                    f"decode('{wrapped.hex()}','hex'),'{SOURCE}');\n"
                    "INSERT INTO target_channels (tenant_id,sender_identity_id,tg_chat_id,probe_state,"
                    "can_send,checked_at,content_protected,bot_role) "
                    f"VALUES ({tenant},{identity},{identity},'SUCCEEDED',true,now(),false,'administrator');"
                )
                fixture[identity] = (tenant, dek, plaintext)
        return fixture

    def snapshot(self):
        result = self.sql(
            "SELECT json_agg(entry ORDER BY identity_id) FROM ("
            "SELECT s.identity_id, s.kek_id, encode(s.dek_ciphertext,'hex') AS wrapped,"
            "to_jsonb(s) - 'dek_ciphertext' - 'kek_id' AS sealed, to_jsonb(c) AS probe "
            "FROM identity_secrets s JOIN target_channels c ON c.sender_identity_id=s.identity_id"
            ") entry;"
        )
        return {entry["identity_id"]: entry for entry in json.loads(result) or []}

    def command(self, *args, role="kek_rewrap"):
        values = (
            f"postgresql://{role}:{self.password}@127.0.0.1/tgm",
            b64(self.local_key),
            self.token,
        )
        return self.pg_exec(
            "sh", "-ec",
            'IFS= read -r TGM_DB_URL_KEK_REWRAP; IFS= read -r TGM_LOCAL_KEK; '
            'IFS= read -r TGM_OPENBAO_TOKEN; '
            'export TGM_DB_URL_KEK_REWRAP TGM_LOCAL_KEK TGM_OPENBAO_TOKEN; '
            'exec env TGM_PROFILE=development TGM_OPENBAO_ADDR=https://127.0.0.1:8200 '
            'TGM_OPENBAO_KEY=drill-dst TGM_OPENBAO_KEY_VERSION=1 TGM_OPENBAO_CACERT=/rewrap-ca.crt '
            '/tmp/tgm-drill kek-rewrap --source-backend env --target-backend openbao "$@"',
            "tgm-drill", *args, data=("\n".join(values) + "\n").encode(), check=False,
        )

    def rewrap(self, *, expected, rows=None, stopped=False):
        args = [] if rows is None else ["--execute", "--approval-ref", self.reference, "--max-rows", str(rows)]
        result = self.command(*args)
        report = REPORT.search(result.stdout)
        require(report is not None, "CLI 缺少重包汇总")
        scanned, rewrapped, stopped_by_rows, dry_run = report.groups()
        require((int(scanned), int(rewrapped)) == expected, "CLI 重包计数不符")
        require((stopped_by_rows == b"true", dry_run == b"true") == (stopped, rows is None),
                "CLI 停止或只读标记不符")
        require((result.returncode != 0) == stopped, "CLI 退出状态不符")

    def read_secret(self, row, fixture, backend):
        require(row["kek_id"] == backend, "凭据与指定 KEK 不匹配")
        identity = row["identity_id"]
        tenant, expected_dek, expected_plaintext = fixture[identity]
        identity_bytes = identity.to_bytes(8, "big")
        wrapped = bytes.fromhex(row["wrapped"])
        if backend == SOURCE:
            aad = b"tgm:kek:v1:" + tenant.to_bytes(8, "big") + identity_bytes
            dek = AESGCM(self.local_key).decrypt(wrapped[:12], wrapped[12:], aad)
        else:
            context = b64(json.dumps({"tgm:identity_id": str(identity), "tgm:tenant_id": str(tenant)},
                                     separators=(",", ":")).encode())
            response = self.bao_write("transit/decrypt/drill-dst",
                                      {"ciphertext": wrapped.decode(), "context": context}, self.token)
            dek = base64.b64decode(json.loads(response)["data"]["plaintext"], validate=True)
        require(dek == expected_dek, "读回的 DEK 不一致")
        sealed = row["sealed"]
        plaintext = AESGCM(dek).decrypt(bytes.fromhex(sealed["nonce"][2:]),
                                       bytes.fromhex(sealed["secret_ciphertext"][2:]),
                                       b"tgm:identity_secrets:secret:v1:" + identity_bytes)
        require(plaintext == expected_plaintext, "合成凭据读回不一致")

    def verify_rows(self, before, after, migrated):
        require(before.keys() == after.keys(), "重包改变了身份集合")
        for identity, original in before.items():
            row = after[identity]
            if identity not in migrated:
                require(row == original, "未重包行或探针发生变动")
                continue
            require(row["kek_id"] == TARGET and row["wrapped"] != original["wrapped"]
                    and row["sealed"] == original["sealed"], "重包改变了凭据内容或未更新包裹层")

    def verify_probes(self, before, after, migrated):
        for identity in migrated:
            probe = after[identity]["probe"]
            require(probe["probe_generation"] == before[identity]["probe"]["probe_generation"] + 1
                    and probe["probe_state"] == "PENDING"
                    and all(probe[name] is None for name in ("can_send", "checked_at", "content_protected", "bot_role")),
                    "重包未作废旧探针")

    def scenario(self):
        root, share = self.step("setup", self.setup)
        fixture = self.step("seed", self.seed)
        baseline = self.snapshot()
        require(baseline.keys() == fixture.keys(), "合成数据集不完整")
        for row in baseline.values():
            self.read_secret(row, fixture, SOURCE)
        archive = self.step("synthetic_backup", lambda: self.pg_exec(
            "pg_dump", "--format=custom", "--create", "-U", "postgres", "-d", "tgm").stdout)
        migration_ledger = self.sql("SELECT md5(json_agg(m ORDER BY version)::text) FROM _sqlx_migrations m;")

        def dry_run():
            wrong_role = self.command(role="app_user")
            require(wrong_role.returncode != 0 and "受限角色".encode() in wrong_role.stderr,
                    "重包命令未拒绝 app_user")
            missing_approval = self.command("--execute")
            require(missing_approval.returncode != 0 and b"--approval-ref" in missing_approval.stderr,
                    "执行未拒绝缺少批准编号")
            self.rewrap(expected=(5, 0))
            require(self.snapshot() == baseline, "只读重包改变了数据或探针")

        def bounded():
            self.rewrap(expected=(4, 2), rows=2, stopped=True)
            current = self.snapshot()
            self.verify_rows(baseline, current, first_batch)
            return current

        def sealed_target():
            self.bao("operator", "seal", token=root)
            require(self.bao("status", "-format=json", check=False).returncode == 2,
                    "隔离 OpenBao 未进入 sealed 状态")
            result = self.command("--execute", "--approval-ref", self.reference)
            require(result.returncode != 0 and "KEK 操作失败".encode() in result.stderr,
                    "目标不可用时 CLI 未拒绝有待重包数据的执行")
            require(self.snapshot() == partial, "目标不可用时行或探针发生变动")
            self.unseal(share)

        def resume():
            self.rewrap(expected=(3, 3), rows=10)
            current = self.snapshot()
            self.verify_rows(baseline, current, fixture.keys())
            require(all(current[identity] == partial[identity] for identity in first_batch),
                    "续跑重新处理了已经提交的行")
            for row in current.values():
                self.read_secret(row, fixture, TARGET)
            self.rewrap(expected=(0, 0), rows=10)
            require(self.snapshot() == current, "重跑已完成任务改变了数据")
            return current

        def restore():
            self.pg_exec("dropdb", "-U", "postgres", "tgm")
            self.pg_exec("pg_restore", "--exit-on-error", "--create", "-U", "postgres", "-d", "postgres",
                         data=archive)
            require(self.snapshot() == baseline, "恢复后行或探针与重包前不一致")
            require(self.sql("SELECT md5(json_agg(m ORDER BY version)::text) FROM _sqlx_migrations m;")
                    == migration_ledger, "恢复后的迁移账本不一致")
            for row in self.snapshot().values():
                self.read_secret(row, fixture, SOURCE)
            self.rewrap(expected=(5, 0))

        def tenant_rollback():
            corrupt_identity = sorted(fixture)[3]
            self.sql(f"UPDATE identity_secrets SET dek_ciphertext=decode('00','hex') "
                     f"WHERE identity_id={corrupt_identity};")
            damaged = self.snapshot()
            result = self.command("--execute", "--approval-ref", self.reference)
            require(result.returncode != 0 and "源后端解开".encode() in result.stderr,
                    "后续租户的合成坏行未触发失败")
            self.verify_rows(damaged, self.snapshot(), first_batch)

        first_batch = set(sorted(fixture)[:2])
        self.step("dry_run_and_cli_guards", dry_run)
        partial = self.step("bounded_commit", bounded)
        self.step("sealed_target_preserves_committed_rows", sealed_target)
        complete = self.step("resume_and_target_readback", resume)
        self.step("restore_synthetic_backup_and_read_old_kek", restore)
        self.step("tenant_transaction_rollback", tenant_rollback)
        print(f"synthetic_backup_sha256={hashlib.sha256(archive).hexdigest()}")
        self.step("probe_invalidation", lambda: (
            self.verify_probes(baseline, partial, first_batch),
            self.verify_probes(baseline, complete, fixture),
        ))

    def cleanup(self):
        def owned():
            return docker("ps", "-aq", "--filter", f"label={self.label}").stdout.decode().split()

        for name in (self.openbao, self.pg):
            identities = owned()
            if identities:
                containers = json.loads(docker("inspect", *identities).stdout)
                for entry in containers:
                    if entry["Name"] == "/" + name:
                        docker("rm", "--force", "--volumes", entry["Id"])
        require(not owned(), "临时容器清理未完成")


def interrupt(_signal, _frame):
    raise KeyboardInterrupt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True, help="与仓库迁移对应的 GNU/Linux tgm 二进制")
    binary = parser.parse_args().binary.resolve(strict=True)
    signal.signal(signal.SIGTERM, interrupt)
    with tempfile.TemporaryDirectory(prefix="tgm-rewrap-drill-", dir="/tmp") as directory:
        drill = Drill(binary, Path(directory))
        print(f"drill={drill.reference}", flush=True)
        try:
            drill.scenario()
        except (DrillError, OSError, ValueError, KeyError, subprocess.TimeoutExpired, KeyboardInterrupt) as error:
            detail = str(error) if isinstance(error, DrillError) else type(error).__name__
            print(f"{drill.stage}=fail ({detail})", flush=True)
            print("rewrap_isolated_e2e_drill=fail", flush=True)
            return 1
        finally:
            drill.step("cleanup", drill.cleanup)
    print("rewrap_isolated_e2e_drill=pass")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
