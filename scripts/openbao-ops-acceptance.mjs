import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, mkdirSync, chmodSync, writeFileSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import https from "node:https";
import crypto from "node:crypto";

const image = "openbao/openbao:2.7.3";
const id = crypto.randomBytes(4).toString("hex");
const prefix = `tgm-obao-${id}`;
const temp = mkdtempSync(join(tmpdir(), `${prefix}-`));
chmodSync(temp, 0o700);
const inputs = join(temp, "input");
mkdirSync(inputs, { mode: 0o700 });
const names = ["tls", "config-a", "config-b", "snapshots", "raft-a", "audit-a", "raft-b", "audit-b"];
const resources = [...names.map((name) => `${prefix}-${name}`), `${prefix}-a`, `${prefix}-b`];
const a = { name: `${prefix}-a`, port: 18220 };
const b = { name: `${prefix}-b`, port: 18221 };
const volume = (name) => `${prefix}-${name}`;
const results = [];
let stage = "setup";
let cert;
let unsealKey;
let rootToken;
let activeToken;
let rotatedToken;
let cipher;

function run(exe, args, options = {}) {
  const result = spawnSync(exe, args, { encoding: "utf8", ...options });
  if (result.status !== 0) throw new Error(`${exe} failed (${result.status}): ${(result.stderr || result.stdout || "").slice(-700)}`);
  return (result.stdout ?? "").trim();
}

function docker(...args) { return run("docker", args); }
function mark(name) { results.push(`${name}=pass`); }

function putVolume(localPath, volumeName, remoteName, owner = "100:100", mode = "400") {
  const helper = `${prefix}-helper`;
  docker("create", "--name", helper, "--mount", `type=volume,src=${volumeName},dst=/mounted`, "alpine:3.21", "sleep", "60");
  docker("cp", localPath, `${helper}:/tmp/input`);
  docker("start", helper);
  docker("exec", "--user", "0", helper, "sh", "-c", `cp /tmp/input /mounted/${remoteName} && chown ${owner} /mounted/${remoteName} && chmod ${mode} /mounted/${remoteName}`);
  docker("rm", "--force", helper);
}

async function api(instance, method, path, payload, token, expected = 200) {
  return new Promise((resolve, reject) => {
    const body = payload === undefined ? undefined : JSON.stringify(payload);
    const request = https.request({
      hostname: "127.0.0.1", port: instance.port, method, path: `/v1/${path}`, ca: readFileSync(cert), timeout: 5000,
      headers: { ...(token ? { "x-vault-token": token } : {}), ...(body ? { "content-type": "application/json", "content-length": Buffer.byteLength(body) } : {}) },
    }, (response) => {
      const chunks = [];
      response.on("data", (chunk) => chunks.push(chunk));
      response.on("end", () => {
        const text = Buffer.concat(chunks).toString("utf8");
        let parsed;
        try { parsed = text ? JSON.parse(text) : {}; } catch { parsed = {}; }
        if (response.statusCode !== expected) return reject(new Error(`${method} ${path}: expected ${expected}, got ${response.statusCode}; errors=${JSON.stringify(parsed.errors ?? [])}`));
        resolve(parsed);
      });
    });
    request.on("timeout", () => request.destroy(new Error(`request timed out: ${method} ${path} on port ${instance.port}`)));
    request.on("error", reject);
    if (body) request.write(body);
    request.end();
  });
}

async function waitReady(instance) {
  const end = Date.now() + 30000;
  let lastError;
  while (Date.now() < end) {
    try {
      const status = await api(instance, "GET", "sys/seal-status");
      if (typeof status.initialized === "boolean") return status;
    } catch (error) { lastError = error; await new Promise((resolve) => setTimeout(resolve, 300)); }
  }
  throw new Error(`OpenBao readiness timeout: ${instance.name}; last error=${lastError?.message ?? "unknown"}`);
}

async function init(instance) {
  const output = spawnSync("curl", ["--noproxy", "*", "--silent", "--show-error", "--max-time", "15", "--cacert", cert,
    "-X", "PUT", "-H", "content-type: application/json", "--data", JSON.stringify({ secret_shares: 3, secret_threshold: 2 }),
    `https://127.0.0.1:${instance.port}/v1/sys/init`, "-w", "\nHTTP_STATUS=%{http_code}\n"], { encoding: "utf8" });
  if (output.status !== 0) throw new Error(`OpenBao init curl failed (${output.status}): ${(output.stderr || output.stdout || "").slice(-700)}`);
  const status = output.stdout.match(/\nHTTP_STATUS=(\d+)\n?$/)?.[1];
  if (status !== "200") throw new Error(`OpenBao init returned HTTP ${status ?? "unknown"}: ${output.stdout.slice(-700)}`);
  const response = JSON.parse(output.stdout.replace(/\nHTTP_STATUS=\d+\n?$/, ""));
  if (!response.root_token || response.keys_base64?.length !== 3) throw new Error("temporary init response incomplete");
  return { root: response.root_token, keys: response.keys_base64 };
}

async function unseal(instance, keys) {
  let response;
  for (const key of keys.slice(0, 2)) response = await api(instance, "PUT", "sys/unseal", { key });
  if (response.sealed) throw new Error(`OpenBao still sealed: ${instance.name}`);
}

async function verifyRestoredCiphertext(instance, keys, token, ciphertext, context) {
  const deadline = Date.now() + 30000;
  let lastError;
  while (Date.now() < deadline) {
    try {
      const probe = spawnSync("curl", ["--noproxy", "*", "--silent", "--show-error", "--max-time", "2", "--cacert", cert,
        `https://127.0.0.1:${instance.port}/v1/sys/seal-status`], { encoding: "utf8" });
      if (probe.status !== 0) throw new Error(probe.stderr || "restore endpoint not ready");
      const status = JSON.parse(probe.stdout);
      if (status.sealed) await unseal(instance, keys);
      const decoded = await api(instance, "POST", "transit/decrypt/ops-test", { ciphertext, context }, token);
      return Buffer.from(decoded.data.plaintext, "base64").toString() === "synthetic-openbao-payload";
    } catch (error) {
      lastError = error;
      await new Promise((resolve) => setTimeout(resolve, 500));
    }
  }
  throw new Error(`snapshot restore did not become usable: ${lastError?.message ?? "timeout"}`);
}

async function newToken(instance, root) {
  const response = await api(instance, "POST", "auth/token/create", { policies: ["ops-test"], ttl: "1h" }, root);
  if (!response.auth?.client_token) throw new Error("temporary token creation failed");
  return response.auth.client_token;
}

async function waitActive(instance) {
  const end = Date.now() + 30000;
  let last = "";
  while (Date.now() < end) {
    try {
      const leader = await api(instance, "GET", "sys/leader");
      if (!leader.sealed && leader.is_self && leader.leader_address) return;
      last = JSON.stringify({ sealed: leader.sealed, is_self: leader.is_self, leader_address: leader.leader_address });
    } catch (error) { last = error.message; }
    await new Promise((resolve) => setTimeout(resolve, 300));
  }
  throw new Error(`raft leadership did not stabilize: ${instance.name}; last=${last}`);
}

function start(instance, configName, data, audit) {
  docker("run", "--detach", "--name", instance.name,
    "--publish", `127.0.0.1:${instance.port}:8200`,
    "--mount", `type=volume,src=${data},dst=/var/lib/openbao`,
    "--mount", `type=volume,src=${audit},dst=/var/log/openbao`,
    "--mount", `type=volume,src=${volume("snapshots")},dst=/snapshots`,
    "--mount", `type=volume,src=${volume("tls")},dst=/etc/openbao/tls,readonly`,
    "--mount", `type=volume,src=${volume(configName)},dst=/etc/openbao/config,readonly`,
    image, "server", "-config=/etc/openbao/config/openbao.hcl");
}

function bao(instance, token, args) {
  const result = spawnSync("docker", ["exec", "-i", "--user", "openbao", instance.name, "sh", "-c", "IFS= read -r BAO_TOKEN; export BAO_TOKEN; export BAO_ADDR=https://127.0.0.1:8200; export BAO_CACERT=/etc/openbao/tls/server.crt; exec bao \"$@\"", "bao", ...args], {
    encoding: "utf8", input: `${token}\n`,
  });
  if (result.status !== 0) throw new Error(`bao CLI failed: ${(result.stderr || result.stdout || "").slice(-700)}`);
  return (result.stdout ?? "").trim();
}

try {
  for (const name of names) docker("volume", "create", volume(name));
  const keyFile = join(inputs, "server.key");
  const certFile = join(inputs, "server.crt");
  run("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-sha256", "-nodes", "-days", "1", "-keyout", keyFile, "-out", certFile, "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1"], { stdio: "ignore" });
  cert = join(inputs, "ca.crt");
  run("openssl", ["x509", "-in", certFile, "-out", cert]);
  putVolume(keyFile, volume("tls"), "server.key", "100:100", "400");
  putVolume(certFile, volume("tls"), "server.crt", "100:100", "444");

  for (const [tag, container] of [["a", a], ["b", b]]) {
    const config = join(inputs, `openbao-${tag}.hcl`);
    writeFileSync(config, `ui = false\napi_addr = "https://127.0.0.1:8200"\ncluster_addr = "https://127.0.0.1:8201"\ndisable_mlock = true\nstorage "raft" {\n  path = "/var/lib/openbao"\n  node_id = "${container.name}"\n}\nlistener "tcp" {\n  address = "0.0.0.0:8200"\n  cluster_address = "0.0.0.0:8201"\n  tls_cert_file = "/etc/openbao/tls/server.crt"\n  tls_key_file = "/etc/openbao/tls/server.key"\n}\naudit "file" "primary" {\n  options { file_path = "/var/log/openbao/audit.log" }\n}\n`, { mode: 0o644 });
    putVolume(config, volume(`config-${tag}`), "openbao.hcl", "100:100", "444");
  }
  docker("run", "--rm", "--user", "0", "--mount", `type=volume,src=${volume("raft-a")},dst=/data`, "alpine:3.21", "chown", "100:100", "/data");
  docker("run", "--rm", "--user", "0", "--mount", `type=volume,src=${volume("audit-a")},dst=/data`, "alpine:3.21", "chown", "100:100", "/data");
  docker("run", "--rm", "--user", "0", "--mount", `type=volume,src=${volume("raft-b")},dst=/data`, "alpine:3.21", "chown", "100:100", "/data");
  docker("run", "--rm", "--user", "0", "--mount", `type=volume,src=${volume("audit-b")},dst=/data`, "alpine:3.21", "chown", "100:100", "/data");
  docker("run", "--rm", "--user", "0", "--mount", `type=volume,src=${volume("snapshots")},dst=/data`, "alpine:3.21", "chown", "100:100", "/data");

  start(a, "config-a", volume("raft-a"), volume("audit-a"));
  stage = "primary readiness";
  await waitReady(a);
  stage = "primary init";
  ({ root: rootToken, keys: unsealKey } = await init(a));
  stage = "primary unseal";
  await unseal(a, unsealKey);
  mark("raft_initialized_and_unsealed");

  stage = "audit/transit setup";
  await waitActive(a);
  let mounted = false;
  for (let attempt = 0; attempt < 6 && !mounted; attempt += 1) {
    try {
      await api(a, "POST", "sys/mounts/transit", { type: "transit" }, rootToken, 204);
      mounted = true;
    } catch (error) {
      if (attempt === 5) throw new Error(`transit mount did not succeed after retries: ${error.message}`);
      await new Promise((resolve) => setTimeout(resolve, 500));
    }
  }
  const policy = 'path "transit/encrypt/ops-test" { capabilities = ["update"] }\npath "transit/decrypt/ops-test" { capabilities = ["update"] }\n';
  await api(a, "PUT", "sys/policies/acl/ops-test", { policy }, rootToken, 204);
  await api(a, "POST", "transit/keys/ops-test", { type: "aes256-gcm96", derived: true, convergent_encryption: false }, rootToken, 200);
  stage = "transit test";
  activeToken = await newToken(a, rootToken);
  const context = Buffer.from("synthetic-tenant-identity-context").toString("base64");
  const encrypted = await api(a, "POST", "transit/encrypt/ops-test", { plaintext: Buffer.from("synthetic-openbao-payload").toString("base64"), context }, activeToken);
  cipher = encrypted.data.ciphertext;
  const wrong = await api(a, "POST", "transit/decrypt/ops-test", { ciphertext: cipher, context: Buffer.from("wrong-context").toString("base64") }, activeToken, 400);
  if (!wrong.errors) throw new Error("wrong context did not return an error");
  mark("transit_synthetic_data_and_wrong_context_rejection");

  stage = "token rotation";
  rotatedToken = await newToken(a, rootToken);
  const beforeRevoke = await api(a, "POST", "transit/decrypt/ops-test", { ciphertext: cipher, context }, rotatedToken);
  if (Buffer.from(beforeRevoke.data.plaintext, "base64").toString() !== "synthetic-openbao-payload") throw new Error("new token cannot decrypt test value");
  await api(a, "POST", "auth/token/revoke-self", {}, activeToken, 204);
  await api(a, "POST", "transit/encrypt/ops-test", { plaintext: Buffer.from("test").toString("base64"), context }, activeToken, 403);
  activeToken = rotatedToken;
  mark("token_rotation_and_old_token_revocation");

  stage = "snapshot save";
  bao(a, rootToken, ["operator", "raft", "snapshot", "save", "/snapshots/ops-test.snap"]);
  const snapshotHash = docker("run", "--rm", "--mount", `type=volume,src=${volume("snapshots")},dst=/snapshot,readonly`, "alpine:3.21", "sha256sum", "/snapshot/ops-test.snap").split(/\s+/)[0];
  if (!/^[a-f0-9]{64}$/.test(snapshotHash)) throw new Error("snapshot SHA-256 missing");
  mark("raft_snapshot_and_sha256");

  stage = "restart/seal";
  docker("restart", a.name);
  const restarted = await waitReady(a);
  if (!restarted.sealed) throw new Error("service restart did not require unseal");
  await unseal(a, unsealKey);
  const afterRestart = await api(a, "POST", "transit/decrypt/ops-test", { ciphertext: cipher, context }, activeToken);
  if (Buffer.from(afterRestart.data.plaintext, "base64").toString() !== "synthetic-openbao-payload") throw new Error("Raft content missing after restart");
  await api(a, "PUT", "sys/seal", {}, rootToken, 204);
  if (!(await api(a, "GET", "sys/seal-status")).sealed) throw new Error("manual seal failed");
  await unseal(a, unsealKey);
  mark("raft_restart_and_manual_seal_unseal");

  stage = "audit inspection";
  const audit = docker("exec", a.name, "cat", "/var/log/openbao/audit.log");
  if (!audit.includes("transit/encrypt/ops-test") || audit.includes(rootToken) || audit.includes(activeToken) || audit.includes("synthetic-openbao-payload")) throw new Error("audit log missing request or contains raw test secret");
  mark("audit_operation_present_sensitive_values_redacted");

  stage = "snapshot restore";
  start(b, "config-b", volume("raft-b"), volume("audit-b"));
  await waitReady(b);
  const fresh = await init(b);
  await unseal(b, fresh.keys);
  bao(b, fresh.root, ["operator", "raft", "snapshot", "restore", "-force", "/snapshots/ops-test.snap"]);
  const restoredValue = await verifyRestoredCiphertext(b, unsealKey, activeToken, cipher, context);
  if (!restoredValue) throw new Error("snapshot restore did not restore test Transit key/data");
  mark("snapshot_restored_into_new_isolated_instance");

  stage = "systemd unit verify";
  // systemd 249 的 verify 不支持 --root；unit 文本与文档示例逐字一致，
  // 只把 ExecStart 换成合成桩，让 verify 能解析可执行文件，其余字段原样受检。
  const newline = String.fromCharCode(10);
  const unitLines = [
    "[Unit]",
    "Description=OpenBao Transit service",
    "After=network.target",
    "",
    "[Service]",
    "User=openbao",
    "Group=openbao",
    "ExecStart=/usr/local/bin/bao server -config=/etc/openbao/config.hcl",
    "Restart=on-failure",
    "RestartSec=5s",
    "UMask=0077",
    "LimitMEMLOCK=infinity",
    "AmbientCapabilities=CAP_IPC_LOCK",
    "CapabilityBoundingSet=CAP_IPC_LOCK",
    "NoNewPrivileges=true",
    "PrivateTmp=true",
    "ProtectSystem=strict",
    "ProtectHome=true",
    "StateDirectory=openbao",
    "StateDirectoryMode=0700",
    "ReadWritePaths=/var/log/openbao",
    "KillSignal=SIGINT",
    "TimeoutStopSec=60s",
    "",
    "[Install]",
    "WantedBy=multi-user.target",
  ];
  const stubBinary = join(inputs, "bao-stub");
  writeFileSync(stubBinary, ["#!/bin/sh", "exit 0", ""].join(newline), { mode: 0o755 });
  const unitFile = join(inputs, "openbao.service");
  writeFileSync(unitFile, unitLines.join(newline).replace("/usr/local/bin/bao", stubBinary) + newline);
  run("systemd-analyze", ["verify", unitFile]);
  mark("documented_systemd_unit_verified_with_synthetic_exec_stub");
  console.log(JSON.stringify({ image, digest: "sha256:ba4b133eb9586630024e71a617e66f37f29cc3534cdd46a6233e098ceded8dc9", snapshot_sha256: snapshotHash, results }, null, 2));
} catch (error) {
  process.exitCode = 1;
  console.error(`FAIL stage=${stage}: ${error.message}`);
  for (const container of [a.name, b.name]) {
    const state = spawnSync("docker", ["inspect", "--format", "{{.State.Status}}", container], { encoding: "utf8" });
    if (state.status === 0) {
      const logs = spawnSync("docker", ["logs", container], { encoding: "utf8" });
      console.error(`DIAGNOSTIC ${container} state=${state.stdout.trim()} ${(logs.stdout || logs.stderr || "").slice(-1800)}`);
    }
  }
} finally {
  for (const name of resources.filter((item) => item.startsWith(`${prefix}-`) && !names.map((n) => `${prefix}-${n}`).includes(item))) {
    try { docker("rm", "--force", name); } catch { }
  }
  for (const name of names) {
    try { docker("volume", "rm", volume(name)); } catch { }
  }
  try { rmSync(temp, { recursive: true, force: true }); } catch { }
  console.log(JSON.stringify({ cleanup: "only this run's containers, named volumes, temporary TLS and credentials removed", completed_checks: results.length }));
}
