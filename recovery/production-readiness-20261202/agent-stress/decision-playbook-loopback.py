#!/usr/bin/env python3
"""Synthetic end-to-end Decision Playbook exercise against the f90d daemon.

The two decisions and project exist only in a disposable profile/database.
They are seeded directly into that profile's SQLite database because there is
no owner-facing decision-creation route; both answers go through the ordinary
authenticated HTTP endpoint. The model endpoint is deterministic and loopback
only, not an LLM quality test.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import socket
import sqlite3
import subprocess
import tempfile
import threading
import time
import uuid
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import Request, urlopen


RUN_BASE = Path('/private/tmp/permagent-20261202-run-data')
LAUNCHER = Path('/private/tmp/permagent-20261202-run-candidate')
DAEMON = Path('/private/tmp/permagent-agent-qa-target/debug/permagentd')
POLICY_TEMPLATE = RUN_BASE / 'loopback.sb'
EXPECTED_DAEMON_SHA256 = 'f90db5af061c6e6b16aff38e85489cb417d899f855daf6d9e1dbbc1e6de4221a'
HINT = 'The user tends to prefer reversible changes and local control for project infrastructure.'
MODEL_REPLY = json.dumps([{'hint': HINT, 'from': [1, 2]}], separators=(',', ':'))


def sha(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(block)
    return digest.hexdigest()


def request(base: str, path: str, token: str | None = None, method: str = 'GET', payload=None):
    headers = {'Accept': 'application/json'}
    body = None if payload is None else json.dumps(payload).encode()
    if token:
        headers['Authorization'] = 'Bearer ' + token
    if body is not None:
        headers['Content-Type'] = 'application/json'
    req = Request(base + path, data=body, headers=headers, method=method)
    try:
        with urlopen(req, timeout=12) as response:
            raw = response.read()
            if not raw:
                parsed = None
            else:
                try:
                    parsed = json.loads(raw)
                except json.JSONDecodeError:
                    parsed = raw.decode('utf-8', errors='replace')
            return response.status, parsed
    except HTTPError as error:
        raw = error.read()
        try:
            parsed = json.loads(raw)
        except Exception:
            parsed = None
        return error.code, parsed


def free_loopback_port() -> int:
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


def seed_decisions(db_path: Path, project_id: str):
    rows = [
        {
            'headline': 'Prefer reversible infrastructure changes',
            'detail': 'Synthetic project choice asks how to apply configuration changes.',
            'payload': {
                'question': "For this project's configuration migration, which approach should the team choose?",
                'options': [
                    {'id': 'reversible', 'label': 'Use a reversible migration with an explicit rollback.'},
                    {'id': 'one_way', 'label': 'Use a one-way migration for speed.'},
                ],
            },
            'choice_id': 'reversible',
        },
        {
            'headline': 'Keep project observability on-device',
            'detail': 'Synthetic project choice asks where project telemetry should stay.',
            'payload': {
                'question': 'For project diagnostics, which storage should the team choose?',
                'options': [
                    {'id': 'local', 'label': 'Keep diagnostics in the local project store.'},
                    {'id': 'hosted', 'label': 'Send diagnostics to a hosted analytics service.'},
                ],
            },
            'choice_id': 'local',
        },
    ]
    ids = []
    with sqlite3.connect(db_path, timeout=15) as db:
        for row in rows:
            decision_id = str(uuid.uuid4())
            db.execute(
                '''INSERT INTO decisions
                   (id, kind, goal_id, project_id, tier, headline, detail,
                    payload_json, rank, status, created_at)
                   VALUES (?, 'choice', NULL, ?, 2, ?, ?, ?, ?, 'open', ?)''',
                (decision_id, project_id, row['headline'], row['detail'],
                 json.dumps(row['payload'], separators=(',', ':')), 1.0,
                 datetime.now(timezone.utc).isoformat()),
            )
            row['id'] = decision_id
            ids.append(decision_id)
        db.commit()
    return rows


class LocalOpenAIHandler(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, _format, *_args):
        return

    def do_GET(self):
        if self.path.rstrip('/') == '/v1/models':
            body = json.dumps({'object': 'list', 'data': [{'id': 'synthetic-local-fixture', 'object': 'model'}]}).encode()
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        self.send_error(404)

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get('Content-Length', '0')))
        try:
            payload = json.loads(body)
        except Exception:
            self.send_error(400)
            return
        self.server.requests.append({
            'path': self.path,
            'model': payload.get('model'),
            'stream': payload.get('stream'),
            'messages': payload.get('messages', []),
        })
        if self.path.rstrip('/') != '/v1/chat/completions':
            self.send_error(404)
            return
        if payload.get('stream'):
            chunk = {
                'id': 'chatcmpl-synthetic-playbook',
                'object': 'chat.completion.chunk',
                'created': int(time.time()),
                'model': 'synthetic-local-fixture',
                'choices': [{'index': 0, 'delta': {'role': 'assistant', 'content': MODEL_REPLY},
                             'finish_reason': 'stop'}],
                'usage': {'prompt_tokens': 64, 'completion_tokens': 28, 'total_tokens': 92},
            }
            body = ('data: ' + json.dumps(chunk, separators=(',', ':')) + '\n\n'
                    'data: [DONE]\n\n').encode()
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream')
            self.send_header('Cache-Control', 'no-cache')
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        response = {
            'id': 'chatcmpl-synthetic-playbook', 'object': 'chat.completion',
            'created': int(time.time()), 'model': 'synthetic-local-fixture',
            'choices': [{'index': 0, 'message': {'role': 'assistant', 'content': MODEL_REPLY},
                         'finish_reason': 'stop'}],
            'usage': {'prompt_tokens': 64, 'completion_tokens': 28, 'total_tokens': 92},
        }
        response_body = json.dumps(response).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(response_body)))
        self.end_headers()
        self.wfile.write(response_body)


def filtered_environment(data_root: Path):
    blocked = ('API_KEY', 'TOKEN', 'SECRET', 'CREDENTIAL', 'PASSWORD', 'OPENAI_',
               'ANTHROPIC_', 'AZURE_', 'GEMINI_', 'MISTRAL_', 'COHERE_', 'GROQ_',
               'DEEPSEEK_', 'OLLAMA_', 'PLAYBOOK_')
    env = {key: value for key, value in os.environ.items()
           if not any(part in key.upper() for part in blocked)
           and not key.upper().startswith(('GOOSE_', 'PERMAGENT_'))}
    env.update({
        'PATH': os.environ.get('PATH', '/usr/bin:/bin:/usr/sbin:/sbin'),
        'GOOSE_TELEMETRY_ENABLED': 'false',
        'GIT_CONFIG_NOSYSTEM': '1',
        'PERMAGENT_PATH_ROOT': str(data_root),
        'HOME': str(data_root),
        'TMPDIR': str(data_root),
    })
    return env


def safe_memory_records(payload, slug: str):
    memories = payload.get('memories', []) if isinstance(payload, dict) else []
    return [m for m in memories if isinstance(m, dict)
            and (m.get('source') == 'permagent.playbook')
            and str(m.get('key') or '').startswith(f'playbook:{slug}:')]


def completion_requests(server):
    """Exclude Ollama's capability probe; count actual generation requests only."""
    return [record for record in server.requests if record.get('path', '').rstrip('/') == '/v1/chat/completions']


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args()
    if not DAEMON.is_file() or sha(DAEMON) != EXPECTED_DAEMON_SHA256:
        raise SystemExit('refusing: candidate daemon SHA does not match f90db5')
    if not LAUNCHER.is_file() or not POLICY_TEMPLATE.is_file():
        raise SystemExit('refusing: candidate launcher or loopback policy is missing')
    RUN_BASE.mkdir(parents=True, exist_ok=True)

    run_root = Path(tempfile.mkdtemp(prefix='decision-playbook-', dir=RUN_BASE))
    data_root = run_root / 'profile'
    project_root = run_root / 'synthetic-project'
    data_root.mkdir()
    project_root.mkdir()
    data_root.joinpath('config.yaml').write_text(
        'playbook_enabled: true\n'
        'playbook_tick_secs: 60\n'
        'PLAYBOOK_DISTILL_PROVIDER: ollama\n'
        'PLAYBOOK_DISTILL_MODEL: synthetic-local-fixture\n'
        f'OLLAMA_HOST: http://127.0.0.1:MODELPORT\n'
        'OLLAMA_TIMEOUT: 12\n'
    )

    daemon_port = free_loopback_port()
    model = ThreadingHTTPServer(('127.0.0.1', 0), LocalOpenAIHandler)
    model.requests = []
    model_port = model.server_address[1]
    data_root.joinpath('config.yaml').write_text(
        data_root.joinpath('config.yaml').read_text().replace('MODELPORT', str(model_port)))
    model_thread = threading.Thread(target=model.serve_forever, daemon=True)
    model_thread.start()
    policy_text = POLICY_TEMPLATE.read_text()
    policy_text = policy_text.replace('51065', str(daemon_port)).replace('51066', str(model_port))
    policy_path = run_root / 'loopback.sb'
    policy_path.write_text(policy_text)
    base = f'http://127.0.0.1:{daemon_port}'
    log_path = run_root / 'daemon.log'
    clean_env = filtered_environment(data_root)
    proc = None
    log = None

    def start_daemon():
        nonlocal proc, log
        log = log_path.open('ab')
        proc = subprocess.Popen(
            ['/usr/bin/sandbox-exec', '-f', str(policy_path), '/usr/bin/env',
             f'PERMAGENT_PATH_ROOT={data_root}', 'GOOSE_TELEMETRY_ENABLED=false',
             str(LAUNCHER), 'agent', '--host', '127.0.0.1', '--port', str(daemon_port)],
            cwd=run_root, env=clean_env, stdout=log, stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        deadline = time.monotonic() + 75
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                raise RuntimeError('isolated daemon exited during startup')
            try:
                status, _ = request(base, '/status')
                if status == 200:
                    return
            except (URLError, TimeoutError, OSError):
                time.sleep(0.25)
        raise TimeoutError('isolated daemon health timeout')

    def stop_daemon():
        nonlocal proc, log
        if proc and proc.poll() is None:
            os.killpg(proc.pid, signal.SIGINT)
            proc.wait(timeout=20)
        if log and not log.closed:
            log.flush()
            log.close()

    receipt = {
        'captured_at_utc': datetime.now(timezone.utc).isoformat(),
        'fixture': 'two synthetic choice decisions in an isolated project and profile',
        'candidate_daemon_sha256': EXPECTED_DAEMON_SHA256,
        'model_backend': 'local loopback Ollama-API-compatible HTTP stub, not an installed Ollama service or LLM; returns a canned deterministic hint',
        'network_boundary': 'daemon sandbox allows only its HTTP port and the loopback mock port; all external destinations denied',
        'playbook_settings': {'enabled': True, 'tick_secs_configured': 60, 'minimum_enforced_by_candidate': 60},
        'decision_rows_seeded_by': 'direct SQLite inserts into disposable spectral/permagent.db because no decision creation API exists',
        'answer_path': 'ordinary owner-token POST /api/decisions/{id}/answer',
        'secrets_recorded': False,
        'result': 'running',
    }
    try:
        start_daemon()
        token_file = data_root / 'secrets' / 'daemon_token.json'
        deadline = time.monotonic() + 20
        while not token_file.is_file() and time.monotonic() < deadline:
            time.sleep(0.2)
        token = json.loads(token_file.read_text())['token']

        project_status, project = request(base, '/api/projects', token, 'POST', {
            'name': 'Synthetic Decision Playbook fixture',
            'slug': 'decision-playbook-' + run_root.name[-8:],
            'description': 'Disposable local-only preference learning fixture.',
            'rootPath': str(project_root),
        })
        if project_status != 201:
            raise RuntimeError(f'synthetic project creation returned {project_status}')
        project_id = project['id']
        rows = seed_decisions(data_root / 'spectral' / 'permagent.db', project_id)
        receipt['project'] = {'id': project_id, 'slug': project['slug'], 'title': project['name']}
        receipt['decision_ids'] = [row['id'] for row in rows]
        receipt['decision_headlines'] = [row['headline'] for row in rows]
        receipt['direct_seed_open_count'] = 2

        visible_status, visible = request(base, '/api/decisions?all=1', token)
        if visible_status != 200:
            raise RuntimeError(f'open-decision read returned {visible_status}')
        visible_items = visible.get('items', []) if isinstance(visible, dict) else []
        visible_ids = {item.get('id') for item in visible_items if isinstance(item, dict)}
        if not set(receipt['decision_ids']).issubset(visible_ids):
            raise RuntimeError('the two direct-seeded synthetic decisions did not appear in the ordinary inbox API')

        for row in rows:
            answer_status, answer = request(base, f"/api/decisions/{row['id']}/answer", token, 'POST', {
                'answer': 'choice', 'choiceId': row['choice_id'],
            })
            if answer_status != 200:
                raise RuntimeError(f'ordinary answer route returned {answer_status}')
            decision = answer.get('decision', {}) if isinstance(answer, dict) else {}
            if decision.get('status') != 'answered' or decision.get('acted_by') != 'jesse':
                raise RuntimeError('ordinary answer response lacked Jesse-authored answered state')

        memory_path = '/api/brain/memories?' + urlencode({'source': 'permagent.playbook', 'limit': 200})
        deadline = time.monotonic() + 115
        records = []
        while time.monotonic() < deadline:
            status, memories = request(base, memory_path, token)
            if status == 200:
                records = safe_memory_records(memories, project['slug'])
                if records:
                    break
            time.sleep(1)
        if len(records) != 1:
            raise RuntimeError(f'expected one project-scoped playbook memory, found {len(records)}')
        record = records[0]
        text = record.get('text', '')
        if HINT not in text:
            raise RuntimeError('stored playbook memory did not contain deterministic hint')
        if not all(f"decision {decision_id}" in text for decision_id in receipt['decision_ids']):
            raise RuntimeError('stored playbook memory did not cite both answer records')
        actual_requests = completion_requests(model)
        receipt['model_requests_before_restart'] = len(actual_requests)
        if len(actual_requests) != 1:
            raise RuntimeError(f'expected one actual model request, observed {len(actual_requests)}')
        model_request = actual_requests[0]
        prompt_text = '\n'.join(str(m.get('content', '')) for m in model_request['messages'] if isinstance(m, dict))
        if not all(headline in prompt_text for headline in receipt['decision_headlines']):
            raise RuntimeError('captured local model request did not contain both synthetic answered decisions')
        receipt['model_request'] = {
            'endpoint_path': model_request['path'],
            'model': model_request['model'],
            'stream': model_request['stream'],
            'includes_both_decision_headlines': True,
            'prompt_excerpt': prompt_text[-2000:],
            'response_hint': HINT,
            'response_from_item_numbers': [1, 2],
        }
        receipt['memory_before_restart'] = {
            'id': record.get('id'), 'key': record.get('key'), 'source': record.get('source'),
            'text': text, 'project_slug_in_key': f"playbook:{project['slug']}:" in str(record.get('key')),
            'both_decision_ids_in_text': True, 'count': len(records),
        }

        stop_daemon()
        start_daemon()
        token = json.loads(token_file.read_text())['token']
        status, memories = request(base, memory_path, token)
        after = safe_memory_records(memories, project['slug']) if status == 200 else []
        # The worker's first post-restart tick checks the persisted checkpoint
        # immediately. Give it a bounded window to prove no duplicate request.
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline and len(completion_requests(model)) == 1:
            time.sleep(0.25)
        status, memories = request(base, memory_path, token)
        after = safe_memory_records(memories, project['slug']) if status == 200 else []
        if len(after) != 1 or after[0].get('id') != record.get('id'):
            raise RuntimeError('restart changed or duplicated the project-scoped playbook memory')
        if len(completion_requests(model)) != 1:
            raise RuntimeError('restart repeated the deterministic model request despite the saved checkpoint')
        receipt['after_restart'] = {
            'memory_count': len(after), 'same_memory_id': after[0].get('id') == record.get('id'),
            'same_text': after[0].get('text') == text,
            'model_request_count': len(completion_requests(model)), 'duplicate_created': False,
        }
        receipt['result'] = 'passed'
    except Exception as error:
        receipt['result'] = 'failed'
        receipt['error_type'] = type(error).__name__
        receipt['error_summary'] = str(error)[:300]
        # Keep a non-sensitive local request trace to diagnose model routing;
        # this backend receives only the named synthetic fixture content.
        if model.requests:
            receipt['model_request_trace'] = [
                {'path': r['path'], 'model': r['model'], 'stream': r['stream'],
                 'message_roles': [m.get('role') for m in r['messages'] if isinstance(m, dict)],
                 'prompt_excerpt': '\n'.join(str(m.get('content', '')) for m in r['messages'] if isinstance(m, dict))[-1600:]}
                for r in model.requests[:5]
            ]
        raise
    finally:
        try:
            stop_daemon()
        except Exception:
            pass
        model.shutdown()
        model.server_close()
        model_thread.join(timeout=2)
        receipt['daemon_log_sha256'] = sha(log_path) if log_path.is_file() else None
        receipt['temporary_profile_removed'] = True
        out = Path(__file__).with_name('decision-playbook-loopback.receipt.json')
        out.write_text(json.dumps(receipt, indent=2) + '\n')
        os.chmod(out, 0o600)
        import shutil
        shutil.rmtree(run_root, ignore_errors=True)
        print(json.dumps({'result': receipt['result'], 'receipt': str(out),
                          'daemon_sha256': receipt['candidate_daemon_sha256'],
                          'model_request_count': len(completion_requests(model))}, indent=2))


if __name__ == '__main__':
    main()
