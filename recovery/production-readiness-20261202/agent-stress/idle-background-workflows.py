#!/usr/bin/env python3
"""Reproduce the loopback-only Git Steward + Initiative idle workflow pass.

Requires the already-built candidate daemon wrapper at
/private/tmp/permagent-20261202-run-candidate and macOS sandbox-exec. It creates
only a disposable /private/tmp profile and Git repo. The Steward's real startup
wait is 300 seconds; the script waits for it rather than invoking its internals.
No decisions are answered or approved. The profile is retained for inspection.
"""
from __future__ import annotations
import hashlib
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid
from datetime import datetime, timezone

WRAPPER = Path('/private/tmp/permagent-20261202-run-candidate')
DAEMON = Path('/private/tmp/permagent-agent-qa-target/debug/permagentd')
BASE_TMP = Path('/private/tmp')


def sha(path: Path) -> str:
    h = hashlib.sha256()
    with path.open('rb') as f:
        for block in iter(lambda: f.read(1024 * 1024), b''):
            h.update(block)
    return h.hexdigest()


def request(base: str, token: str, path: str, method='GET', payload=None):
    data = None if payload is None else json.dumps(payload).encode()
    headers = {'Authorization': 'Bearer ' + token}
    if data is not None:
        headers['Content-Type'] = 'application/json'
    req = urllib.request.Request(base + path, data=data, headers=headers, method=method)
    with urllib.request.urlopen(req, timeout=8) as res:
        return res.status, json.load(res)


def main():
    run = Path(tempfile.mkdtemp(prefix='permagent-idle-workflows-', dir=BASE_TMP))
    data = run / 'data'
    repo = run / 'repo'
    data.mkdir()
    (data / 'gitignore').write_text('')
    (data / 'gitconfig').write_text(f'[core]\n\texcludesFile = {data / "gitignore"}\n')
    repo.mkdir()
    sock = socket.socket()
    sock.bind(('127.0.0.1', 0))
    port = sock.getsockname()[1]
    sock.close()
    base = f'http://127.0.0.1:{port}'
    (data / 'config.yaml').write_text('''steward_scan_enabled: true\nsteward_sweep_hours: 1\ninitiative_enabled: true\ninitiative_tick_secs: 5\ninitiative_quiet_secs: 1\ninitiative_cooldown_secs: 21600\ninitiative_surface: inbox\nINITIATIVE_DRAFT_PROVIDER: ""\nINITIATIVE_DRAFT_MODEL: ""\n''')
    subprocess.run(['git', 'init', '-b', 'main', str(repo)], check=True,
                   stdout=subprocess.DEVNULL)
    subprocess.run(['git', '-C', str(repo), 'config', 'user.name', 'Synthetic Fixture'], check=True)
    subprocess.run(['git', '-C', str(repo), 'config', 'user.email', 'fixture@invalid.local'], check=True)
    (repo / 'README.md').write_text('# synthetic idle agent fixture\n')
    subprocess.run(['git', '-C', str(repo), 'add', 'README.md'], check=True)
    subprocess.run(['git', '-C', str(repo), 'commit', '-m', 'fixture baseline'], check=True,
                   stdout=subprocess.DEVNULL)
    dirty = repo / 'UNCOMMITTED-FIXTURE.txt'
    dirty.write_text('Synthetic dirty marker.\n')
    expected_status = subprocess.check_output(['git', '-C', str(repo), 'status', '--short', '--branch'], text=True)

    profile = data / 'loopback.sb'
    profile.write_text(f'''(version 1)\n(deny default)\n(allow file-read*)\n(deny file-read* (subpath "/Users/j"))\n(allow file-write* (subpath "{data}"))\n(allow file-write* (literal "/dev/null"))\n(deny file-write* (subpath "/Users/j"))\n(allow process-fork)\n(allow process-exec*)\n(allow signal)\n(allow sysctl-read)\n(allow mach-lookup)\n(allow network-bind (local ip "localhost:{port}"))\n(allow network-inbound (local ip "localhost:{port}"))\n(allow network-outbound (remote ip "localhost:{port}"))\n''')

    env = {k: v for k, v in os.environ.items()
           if not any(s in k.upper() for s in ('API_KEY', 'TOKEN', 'SECRET', 'CREDENTIAL', 'PASSWORD'))
           and not k.upper().startswith(('GOOSE_', 'PERMAGENT_', 'OPENAI_', 'ANTHROPIC_',
                                        'AZURE_', 'GEMINI_', 'MISTRAL_', 'COHERE_',
                                        'GROQ_', 'DEEPSEEK_', 'OLLAMA_'))}
    env['PATH'] = env.get('PATH', '/usr/bin:/bin:/usr/sbin:/sbin')
    env['GOOSE_TELEMETRY_ENABLED'] = 'false'
    env['GIT_OPTIONAL_LOCKS'] = '0'
    env['GIT_CONFIG_GLOBAL'] = str(data / 'gitconfig')
    env['GIT_CONFIG_NOSYSTEM'] = '1'
    (data / 'provenance.json').write_text(json.dumps({
        'captured_at_utc': datetime.now(timezone.utc).isoformat(),
        'wrapper_sha256': sha(WRAPPER), 'daemon_sha256': sha(DAEMON),
        'network_policy': f'localhost:{port} only', 'home_read_write': 'denied',
        'data_root': str(data), 'repo': str(repo), 'port': port,
    }, indent=2) + '\n')

    log = (run / 'daemon.log').open('w')
    proc = None
    def start():
        nonlocal proc, log
        if log.closed:
            log = (run / 'daemon.log').open('a')
        proc = subprocess.Popen([
            '/usr/bin/sandbox-exec', '-f', str(profile), '/usr/bin/env',
            f'PERMAGENT_PATH_ROOT={data}', 'GOOSE_TELEMETRY_ENABLED=false',
            str(WRAPPER), 'agent', '--host', '127.0.0.1', '--port', str(port),
        ], cwd=run, env=env, stdout=log, stderr=subprocess.STDOUT)
        (data / 'last-start.json').write_text(json.dumps({
            'started_at_utc': datetime.now(timezone.utc).isoformat(),
            'wrapper_sha256': sha(WRAPPER), 'daemon_sha256': sha(DAEMON),
        }, indent=2) + '\n')
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                raise RuntimeError(f'daemon exited: {proc.returncode}; see {run}/daemon.log')
            try:
                with urllib.request.urlopen(base + '/status', timeout=2) as res:
                    if res.status == 200:
                        return
            except Exception:
                time.sleep(1)
        raise TimeoutError(f'daemon did not become healthy; see {run}/daemon.log')

    def stop():
        nonlocal proc, log
        if proc and proc.poll() is None:
            proc.send_signal(signal.SIGINT)
            proc.wait(timeout=20)
        log.flush()
        log.close()

    try:
        start()
        token = json.loads((data / 'secrets' / 'daemon_token.json').read_text())['token']
        project_name = 'Synthetic Idle Agent ' + run.name[-8:]
        status, project = request(base, token, '/api/projects', 'POST', {
            'name': project_name,
            'slug': 'synthetic-' + run.name[-8:],
            'description': 'Disposable loopback-only workflow fixture.',
            'rootPath': str(repo),
        })
        if status != 201:
            raise RuntimeError(f'project creation returned {status}')
        accepted = []
        for _ in range(3):
            event = {
                'event_id': str(uuid.uuid4()),
                'event_type': 'terminal_command_completed',
                'source_surface': 'terminal',
                'timestamp': datetime.now(timezone.utc).isoformat(),
                'project_id': project['id'],
                'payload': {'command': 'git status --short --branch', 'exit_code': 0,
                            'working_directory': str(repo)},
                'tier': 'always',
            }
            _, result = request(base, token, '/activity/emit', 'POST', event)
            if result.get('accepted') is not True:
                raise RuntimeError('synthetic activity event was rejected')
            accepted.append(result['event_id'])
            time.sleep(1)

        def snapshot():
            _, decisions_body = request(base, token, '/api/decisions')
            decisions = decisions_body.get('items', [])
            matches = [d for d in decisions if d.get('kind') == 'automation_proposal'
                       and 'git status --short --branch' in d.get('headline', '')]
            _, cards = request(base, token, f"/api/projects/{project['id']}/cards")
            steward_cards = [c for c in cards if (c.get('metadataJson') or {}).get('steward_report')]
            _, status_body = request(base, token, '/api/henry/status')
            briefings = [b for b in status_body.get('briefings', [])
                         if project_name in b.get('summary', '')]
            return {'decisions': matches, 'cards': steward_cards, 'briefings': briefings}

        # Initiative is fast and deterministic with its draft provider explicitly empty.
        deadline = time.monotonic() + 60
        first = snapshot()
        while not first['decisions'] and time.monotonic() < deadline:
            time.sleep(2)
            first = snapshot()
        if len(first['decisions']) != 1:
            raise RuntimeError(f'expected one Initiative decision, got {len(first["decisions"])}')

        # Git Steward's production loop waits 300s after startup.
        deadline = time.monotonic() + 360
        while not first['cards'] and time.monotonic() < deadline:
            time.sleep(5)
            first = snapshot()
        if len(first['cards']) != 1 or len(first['briefings']) != 1:
            raise RuntimeError('expected one Steward card and one owner briefing')
        first_ids = {'decision': first['decisions'][0]['id'], 'card': first['cards'][0]['id'],
                     'briefing': first['briefings'][0]['id']}
        stop()
        start()
        token = json.loads((data / 'secrets' / 'daemon_token.json').read_text())['token']
        persisted = snapshot()
        if (len(persisted['decisions']) != 1
                or persisted['decisions'][0]['id'] != first_ids['decision']
                or len(persisted['cards']) != 1
                or persisted['cards'][0]['id'] != first_ids['card']
                or len(persisted['briefings']) != 1
                or persisted['briefings'][0]['id'] != first_ids['briefing']):
            raise RuntimeError('persisted user-facing records changed across restart')

        # Wait through the restarted Steward delay too; the existing alert checkpoint must dedupe.
        deadline = time.monotonic() + 360
        while time.monotonic() < deadline:
            time.sleep(5)
        after = snapshot()
        after_ids = {'decision': after['decisions'][0]['id'] if len(after['decisions']) == 1 else None,
                     'card': after['cards'][0]['id'] if len(after['cards']) == 1 else None,
                     'briefing': after['briefings'][0]['id'] if len(after['briefings']) == 1 else None}
        if any(len(after[k]) != 1 for k in after):
            raise RuntimeError('post-restart tick duplicated or lost a user-facing record')
        if after_ids != first_ids:
            raise RuntimeError(f'post-restart record IDs changed: {after_ids}')
        final_status = subprocess.check_output(['git', '-C', str(repo), 'status', '--short', '--branch'], text=True)
        receipt = {
            'events_accepted': len(accepted),
            'project': {k: project.get(k) for k in ('id', 'name', 'slug', 'rootPath')},
            'record_ids': first_ids,
            'counts_after_first_sweep': {k: len(first[k]) for k in first},
            'counts_after_restart_sweep': {k: len(after[k]) for k in after},
            'git_status_unchanged': final_status == expected_status,
            'expected_git_status': expected_status.strip(),
            'final_git_status': final_status.strip(),
            'run_root': str(run),
        }
        (data / 'receipt.json').write_text(json.dumps(receipt, indent=2) + '\n')
        print(json.dumps(receipt, indent=2))
    finally:
        stop()

if __name__ == '__main__':
    main()
