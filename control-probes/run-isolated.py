import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time
import uuid


ROOT = Path(__file__).resolve().parent.parent
IMAGE = 'sha256:b0f9560a2de083e2cc7382e75f808c7381a32852a7ec49117deedb300e552b24'


def command(arguments, **kwargs):
    return subprocess.run(arguments, text=True, capture_output=True, check=True, timeout=30, **kwargs)


def run_fixed(filename, name, database, label):
    container_id = None
    try:
        container_id = command(['docker', 'run', '--pull=never', '-d', '--rm', '--name', name,
                                '--network', 'none', '--label', 'tgm.task=' + label,
                                '--tmpfs', '/var/lib/postgresql/data:rw,nosuid,nodev,size=256m',
                                '-e', 'POSTGRES_HOST_AUTH_METHOD=trust', IMAGE,
                                '-c', 'shared_buffers=32MB', '-c', 'unix_socket_permissions=0700']).stdout.strip()
        inspected = json.loads(command(['docker', 'inspect', container_id]).stdout)[0]
        if (inspected['Id'] != container_id or inspected['Image'] != IMAGE
                or inspected['HostConfig']['NetworkMode'] != 'none'
                or inspected['Config']['Labels'].get('tgm.task') != label
                or inspected['Mounts'] or inspected['HostConfig']['PortBindings']):
            raise AssertionError('unexpected disposable container identity')
        deadline = time.monotonic() + 25
        while True:
            logs = command(['docker', 'logs', container_id])
            ready = subprocess.run(['docker', 'exec', container_id, 'pg_isready', '-q', '-U', 'postgres'], capture_output=True, timeout=5)
            if ready.returncode == 0 and 'PostgreSQL init process complete; ready for start up.' in logs.stdout:
                break
            if time.monotonic() > deadline:
                raise TimeoutError('isolated PostgreSQL initialization')
            time.sleep(0.2)
        command(['docker', 'exec', container_id, 'createdb', '-U', 'postgres', database])
        marker = uuid.uuid4().hex
        sql = "CREATE TABLE review_identity(marker text); INSERT INTO review_identity VALUES ('" + marker + "'); SELECT current_database() || ':' || current_setting('server_version_num') || ':' || marker FROM review_identity;"
        identity = command(['docker', 'exec', container_id, 'psql', '-X', '-qAt', '-v', 'ON_ERROR_STOP=1', '-U', 'postgres', '-d', database, '-c', sql]).stdout.strip()
        if identity != database + ':170011:' + marker:
            raise AssertionError('database identity marker mismatch')
        child = subprocess.Popen([sys.executable, str(ROOT / filename)], cwd=ROOT, env={**os.environ, 'PYTHONDONTWRITEBYTECODE': '1'}, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True)
        try:
            output, errors = child.communicate(timeout=45)
        finally:
            try:
                os.killpg(child.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            if child.poll() is None:
                child.wait(timeout=5)
        if child.returncode:
            raise RuntimeError(filename + ' failed: ' + errors[-1800:])
        return {'script': filename, 'sha256': hashlib.sha256((ROOT / filename).read_bytes()).hexdigest(), 'container_id': container_id, 'result': json.loads(output.strip())}
    finally:
        if container_id:
            inspected = json.loads(command(['docker', 'inspect', container_id]).stdout)[0]
            if inspected['Id'] != container_id or inspected['Config']['Labels'].get('tgm.task') != label:
                raise AssertionError('refusing cleanup of unrecognized container')
            command(['docker', 'rm', '-f', '-v', container_id])
            absent = subprocess.run(['docker', 'inspect', container_id], capture_output=True, timeout=10)
            if absent.returncode == 0:
                raise AssertionError('disposable container cleanup failed')


def main():
    results = [
        run_fixed('control-probes/supervisor-v3-process.py', 'tgm-g5-supervisor-v3-recheck-20261207', 'g5_isolated', 'g5-supervisor-v3-recheck'),
        run_fixed('control-probes/atomic-cleanup-decision.py', 'tgm-g5-atomic-decision-20261207', 'g5_atomic_isolated', 'g5-atomic-decision'),
    ]
    probe = command([sys.executable, str(ROOT / 'control-probes/atomic-boundary-failure.py')], cwd=ROOT, env={**os.environ, 'PYTHONDONTWRITEBYTECODE': '1'})
    results.append({'script': 'control-probes/atomic-boundary-failure.py', 'sha256': hashlib.sha256((ROOT / 'control-probes/atomic-boundary-failure.py').read_bytes()).hexdigest(), 'result': json.loads(probe.stdout)})
    print(json.dumps(results, ensure_ascii=False))


if __name__ == '__main__':
    main()
