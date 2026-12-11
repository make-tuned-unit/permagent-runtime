#!/usr/bin/env python3
"""Isolated ordinary-Chat Forecaster check using synthetic local series + Ollama.

The daemon is fenced to its temporary profile and loopback Ollama. The only
market observations are generated below; no collector or external provider is
configured. Pass an explicit daemon and its expected SHA for each run.
"""
from __future__ import annotations

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import datetime as dt
import hashlib
import json
import math
import os
import re
from pathlib import Path
import signal
import socket
import sqlite3
import subprocess
import tempfile
import time
import urllib.parse
import urllib.error
import urllib.request
import uuid


BASE = Path('/private/tmp/permagent-forecaster-runs')
MODEL = 'hf.co/openbmb/MiniCPM5-2B-GGUF:Q4_K_M'
OLLAMA = 'http://127.0.0.1:11434'
REQUESTED_CONTEXT = 16384
MODEL_PROVIDER = 'ollama'
USE_DETERMINISTIC_FIXTURE = False
FOCUSED_REAL_CHAT = False
DEFAULT_DISCOVERY = False


def sha(path: Path) -> str:
    h = hashlib.sha256()
    with path.open('rb') as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b''):
            h.update(chunk)
    return h.hexdigest()


def port() -> int:
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        return int(s.getsockname()[1])


def request(base: str, path: str, token: str | None = None,
            method: str = 'GET', body=None, timeout: int = 30):
    headers = {'Accept': 'application/json'}
    data = None
    if token:
        headers['Authorization'] = f'Bearer {token}'
    if body is not None:
        headers['Content-Type'] = 'application/json'
        data = json.dumps(body).encode()
    req = urllib.request.Request(base + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as response:
            raw = response.read()
            if not raw:
                payload = None
            else:
                try:
                    payload = json.loads(raw)
                except json.JSONDecodeError:
                    payload = raw.decode('utf-8', errors='replace')
            return response.status, payload
    except urllib.error.HTTPError as exc:
        raw = exc.read()
        try:
            payload = json.loads(raw) if raw else None
        except Exception:
            payload = raw.decode('utf-8', errors='replace')
        return exc.code, payload


def ollama_resident_models() -> list[str]:
    if USE_DETERMINISTIC_FIXTURE:
        return []
    with urllib.request.urlopen(OLLAMA + '/api/ps', timeout=3) as response:
        payload = json.loads(response.read())
    return [str(row.get('name', 'unknown')) for row in payload.get('models', [])]


def ollama_installed_models() -> list[dict]:
    if USE_DETERMINISTIC_FIXTURE:
        return [{'name': MODEL, 'digest': 'in-process-fixture', 'size': 0}]
    with urllib.request.urlopen(OLLAMA + '/api/tags', timeout=3) as response:
        payload = json.loads(response.read())
    return [{'name': str(row.get('name', 'unknown')),
             'digest': row.get('digest'), 'size': row.get('size')}
            for row in payload.get('models', [])]


def ollama_model_info() -> dict:
    if USE_DETERMINISTIC_FIXTURE:
        return {'trained_context': 16384, 'modelfile_num_ctx': 16384,
                'ollama_server_default_context': None, 'capabilities': ['tools']}
    body = json.dumps({'model': MODEL}).encode()
    req = urllib.request.Request(OLLAMA + '/api/show', data=body,
                                 headers={'Content-Type': 'application/json'})
    with urllib.request.urlopen(req, timeout=5) as response:
        payload = json.loads(response.read())
    trained = next((int(value) for key, value in payload.get('model_info', {}).items()
                   if key.endswith('.context_length') and isinstance(value, int)), None)
    parameters = payload.get('parameters', '')
    configured = None
    for line in parameters.splitlines():
        pieces = line.split()
        if len(pieces) == 2 and pieces[0] == 'num_ctx':
            try:
                configured = int(pieces[1])
            except ValueError:
                pass
    return {'trained_context': trained, 'modelfile_num_ctx': configured,
            'ollama_server_default_context': 4096 if configured is None else None,
            'capabilities': payload.get('capabilities', [])}


def host_resource_snapshot() -> dict:
    memory = subprocess.run(['memory_pressure', '-Q'], capture_output=True,
                            text=True, timeout=5, check=True).stdout
    swap = subprocess.run(['sysctl', 'vm.swapusage'], capture_output=True,
                          text=True, timeout=5, check=True).stdout.strip()
    disk = subprocess.run(['df', '-k', '/private/tmp'], capture_output=True,
                          text=True, timeout=5, check=True).stdout.splitlines()[-1].split()
    free_match = next((line for line in memory.splitlines()
                       if 'System-wide memory free percentage:' in line), '')
    free_pct = float(free_match.rsplit(':', 1)[1].strip().rstrip('%')) if free_match else None
    available_disk_bytes = int(disk[3]) * 1024 if len(disk) > 3 else None
    return {'memory_free_percent': free_pct, 'swap_usage': swap,
            'private_tmp_available_bytes': available_disk_bytes}


def clean_env(profile: Path, ollama_host: str = OLLAMA) -> dict[str, str]:
    blocked = ('API_KEY', 'TOKEN', 'SECRET', 'CREDENTIAL', 'PASSWORD',
               'OPENAI_', 'ANTHROPIC_', 'AZURE_', 'GEMINI_', 'MISTRAL_',
               'COHERE_', 'GROQ_', 'DEEPSEEK_', 'OLLAMA_', 'GOOSE_', 'PERMAGENT_')
    env = {k: v for k, v in os.environ.items()
           if not any(part in k.upper() for part in blocked)}
    env.update({
        'PATH': os.environ.get('PATH', '/usr/bin:/bin:/usr/sbin:/sbin'),
        'HOME': str(profile),
        'TMPDIR': str(profile),
        'PERMAGENT_PATH_ROOT': str(profile),
        'OLLAMA_HOST': ollama_host,
        'GOOSE_PROVIDER': 'ollama',
        'GOOSE_MODEL': MODEL,
        'GOOSE_TELEMETRY_ENABLED': 'false',
        'GIT_CONFIG_NOSYSTEM': '1',
    })
    if (FOCUSED_REAL_CHAT or DEFAULT_DISCOVERY) and MODEL == 'gemma4:e4b-it-qat':
        env['PERMAGENT_REASONING_EFFORT'] = 'none'
    return env


def start_daemon(launcher: Path, profile: Path, run: Path, daemon_port: int,
                 ollama_host: str = OLLAMA):
    policy = run / 'loopback-only.sb'
    policy.write_text(f'''(version 1)
(deny default)
(allow file-read*)
(deny file-read* (subpath "/Users/j"))
(allow file-write* (subpath "{run}"))
(allow file-write* (literal "/dev/null"))
(deny file-write* (subpath "/Users/j"))
(allow process-fork)
(allow process-exec*)
(allow signal)
(allow sysctl-read)
(allow mach-lookup)
(allow network-bind (local ip "localhost:{daemon_port}"))
(allow network-inbound (local ip "localhost:{daemon_port}"))
(allow network-outbound (remote ip "localhost:{daemon_port}"))
(allow network-outbound (remote ip "localhost:{urllib.parse.urlparse(ollama_host).port or 11434}"))
''')
    base = f'http://127.0.0.1:{daemon_port}'
    log = (run / 'daemon.log').open('ab')
    cmd = ['/usr/bin/sandbox-exec', '-f', str(policy), '/usr/bin/env',
           f'PERMAGENT_PATH_ROOT={profile}', 'GOOSE_TELEMETRY_ENABLED=false',
           f'OLLAMA_HOST={ollama_host}', str(launcher), 'agent', '--host', '127.0.0.1',
           '--port', str(daemon_port)]
    proc = subprocess.Popen(cmd, cwd=run, env=clean_env(profile, ollama_host), stdout=log,
                           stderr=subprocess.STDOUT, start_new_session=True)
    token_path = profile / 'secrets' / 'daemon_token.json'
    deadline = time.monotonic() + 90
    token = None
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            log.flush()
            log.close()
            raise RuntimeError(f'daemon exited early: {proc.returncode}')
        if token_path.is_file():
            try:
                token = json.loads(token_path.read_text())['token']
                code, _ = request(base, '/status', token, timeout=2)
                if code == 200:
                    return proc, log, base, token, policy
            except Exception:
                pass
        time.sleep(.25)
    if proc.poll() is None:
        os.killpg(proc.pid, signal.SIGINT)
        try:
            proc.wait(timeout=20)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            proc.wait(timeout=5)
    log.flush()
    log.close()
    raise TimeoutError('isolated daemon did not become ready; startup child stopped')


def stop(proc, log):
    if proc and proc.poll() is None:
        os.killpg(proc.pid, signal.SIGINT)
        proc.wait(timeout=30)
    if log and not log.closed:
        log.flush()
        log.close()


def seed_series(db_path: Path, project_id: str, series_id: str,
                short: bool = False) -> int:
    now = dt.datetime.now(dt.timezone.utc)
    points = 40 if short else 210
    start = now.date() - dt.timedelta(days=points - 1)
    with sqlite3.connect(db_path, timeout=20) as db:
        db.execute('''INSERT INTO forecaster_series
            (id, project_id, intel_id, source_kind, subject, cadence, label,
             status, last_collected_at, last_error, created_at)
            VALUES (?, ?, NULL, 'npm', ?, 'daily', ?, 'active', ?, NULL, ?)''',
            (series_id, project_id, f'synthetic-{"short" if short else "growth"}-series',
             f'Synthetic fixture · {"short history" if short else "weekly growth trend"}',
             now.isoformat(), now.isoformat()))
        rows = []
        for i in range(points):
            day = start + dt.timedelta(days=i)
            # Deterministic upward trend plus a seven-day seasonal pattern.
            value = 420 + 1.25 * i + 16 * math.sin(2 * math.pi * i / 7) + 2 * math.cos(i / 11)
            rows.append((series_id, day.isoformat(), value))
        db.executemany('INSERT INTO forecaster_points (series_id, ts, value) VALUES (?, ?, ?)', rows)
        db.commit()
    return points


def event_stream(base: str, session_id: str, token: str, timeout: int = 240):
    import http.client
    deadline = time.monotonic() + timeout
    port_num = urllib.parse.urlparse(base).port
    conn = http.client.HTTPConnection('127.0.0.1', port_num, timeout=timeout)
    path = f'/sessions/{urllib.parse.quote(session_id)}/events?token={urllib.parse.quote(token)}'
    conn.request('GET', path, headers={'Accept': 'text/event-stream'})
    response = conn.getresponse()
    if response.status != 200:
        detail = response.read(1000).decode('utf-8', errors='replace')
        conn.close()
        raise RuntimeError(f'event stream HTTP {response.status}: {detail}')
    events, lines = [], []
    try:
        while time.monotonic() < deadline:
            line = response.readline()
            if not line:
                break
            text = line.decode('utf-8', errors='replace').rstrip('\r\n')
            if not text:
                if lines:
                    item = json.loads('\n'.join(lines))
                    events.append(item)
                    lines = []
                    if item.get('type') in ('Finish', 'Error'):
                        return events
            elif text.startswith('data:'):
                lines.append(text[5:].lstrip())
        raise TimeoutError('Chat did not emit a terminal Finish/Error event')
    finally:
        conn.close()


def one_chat(base: str, token: str, project: dict, prompt: str, profile: Path, required_tools=None):
    # Ordinary New Chat followed by the same per-session extension removal
    # endpoint used by the app. No global setting is modified.
    status, session = request(base, '/agent/start', token, 'POST',
                              {'working_dir': project['rootPath']})
    if status != 200 or not session.get('id'):
        raise RuntimeError(f'product agent-start failed: {status} {session!r}')
    sid = session['id']
    status, update = request(base, '/agent/update_provider', token, 'POST', {
        'session_id': sid, 'provider': MODEL_PROVIDER, 'model': MODEL,
        'context_limit': REQUESTED_CONTEXT,
    })
    if status != 200:
        raise RuntimeError(f'could not set session-only Ollama context: HTTP {status}: {update!r}')
    resume_status, resume = request(base, '/agent/resume', token, 'POST',
                                    {'session_id': sid, 'load_model_and_extensions': True})
    if resume_status != 200:
        raise RuntimeError(f'could not await ordinary extension loading: '
                           f'HTTP {resume_status}: {resume!r}')
    status, session_state = request(base, f'/api/sessions/{urllib.parse.quote(sid)}', token)
    if status != 200:
        raise RuntimeError(f'could not read back session-only provider settings: HTTP {status}')
    model_config = session_state.get('model_config') or {}
    if model_config.get('context_limit') != REQUESTED_CONTEXT:
        raise RuntimeError(f'session context did not persist: {model_config!r}')
    extension_status, extension_snapshot = request(
        base, f'/api/sessions/{urllib.parse.quote(sid)}/extensions', token)
    if extension_status != 200:
        raise RuntimeError(f'product session extension readback failed: HTTP {extension_status}')
    extensions_before = [item.get('name') for item in extension_snapshot.get('extensions', [])]
    extensions_removed = []
    for name in extensions_before:
        # Keep the product's real deferred-tool discovery surface available.
        # In auto-mode chat, Forecast's schemas are only sent after this
        # extension manager finds and enables their exact names.
        keep = {'forecast'} if FOCUSED_REAL_CHAT else {'forecast', 'Extension Manager'}
        if DEFAULT_DISCOVERY or name in keep:
            continue
        remove_status, remove_result = request(base, '/agent/remove_extension', token, 'POST',
                                               {'session_id': sid, 'name': name})
        if remove_status != 200:
            raise RuntimeError(f'could not remove session extension {name!r}: '
                               f'HTTP {remove_status}: {remove_result!r}')
        extensions_removed.append(name)
    tool_status, tools = request(
        base, f'/agent/tools?session_id={urllib.parse.quote(sid)}', token)
    if tool_status != 200:
        raise RuntimeError(f'product session tool inventory failed: HTTP {tool_status}')
    tool_names = [item.get('name') for item in tools if isinstance(item, dict)]
    expected_tools = (required_tools if required_tools is not None else
                      {'forecaster_series', 'forecaster_bind', 'forecaster_forecast',
                       'forecaster_brief', 'forecaster_health'})
    if not expected_tools.issubset(set(tool_names)):
        raise RuntimeError(f'product session does not expose expected Forecaster tools: '
                           f'extensions before removal={extensions_before}, tools={tool_names}')
    unrelated_tools = [name for name in tool_names if not name.startswith('forecaster_')]
    tool_bytes = len(json.dumps(tools, ensure_ascii=False))
    tool_token_upper = (tool_bytes + 2) // 3
    if not DEFAULT_DISCOVERY and tool_token_upper + 4096 + 2048 > REQUESTED_CONTEXT:
        raise RuntimeError(f'conservative tool/system headroom check failed: '
                           f'toolUpper={tool_token_upper}, outputReserve=4096, '
                           f'systemReserve=2048, context={REQUESTED_CONTEXT}')
    db_path = profile / 'spectral' / 'permagent.db'
    with sqlite3.connect(db_path) as db:
        saved = db.execute('SELECT extension_data FROM sessions WHERE id = ?', (sid,)).fetchone()
    if not saved:
        raise RuntimeError('isolated session disappeared before extension snapshot check')
    saved_extensions = json.loads(saved[0]).get('enabled_extensions.v0', {}).get('extensions', [])
    saved_names = [item.get('name') for item in saved_extensions]
    expected_extensions = {'forecast'} if FOCUSED_REAL_CHAT else {'forecast', 'Extension Manager'}
    if DEFAULT_DISCOVERY:
        expected_extensions = set(extensions_before)
    if set(saved_names) != expected_extensions:
        raise RuntimeError(f'per-session extension removal did not persist: {saved_names}')
    status, route = request(base, f'/config/chat-route/{urllib.parse.quote(sid)}', token)
    if status != 200:
        raise RuntimeError(f'chat route read failed: {status}')
    message = {'role': 'user', 'created': int(time.time()),
               'content': [{'type': 'text', 'text': prompt}],
               'metadata': {'userVisible': True, 'agentVisible': True}}
    rid = str(uuid.uuid4())
    reply = {'request_id': rid, 'user_message': message, 'origin': 'typed'}
    if not DEFAULT_DISCOVERY:
        reply['expected_chat_route'] = {'provider': MODEL_PROVIDER, 'model': MODEL}
    status, accepted = request(base, f'/sessions/{urllib.parse.quote(sid)}/reply', token,
                               'POST', reply, timeout=30)
    if status != 200:
        raise RuntimeError(f'Chat reply rejected: HTTP {status}: {accepted!r}')
    events = event_stream(base, sid, token, timeout=720 if DEFAULT_DISCOVERY else 240)
    status, stored = request(base, f'/api/sessions/{urllib.parse.quote(sid)}', token)
    if status != 200:
        raise RuntimeError(f'Chat session readback failed: {status}')
    return sid, route, events, stored, {
        'extensions_before_removal': extensions_before,
        'extensions_removed_via_product_api': extensions_removed,
        'persisted_session_extensions': saved_names,
        'tools': tool_names,
        'unrelated_core_tools_still_available': unrelated_tools,
        'tool_definitions_bytes': tool_bytes,
        'tool_definition_token_estimate_upper_bound': tool_token_upper,
        'session_context_limit': model_config.get('context_limit'),
        'goose_mode': session_state.get('goose_mode'),
        'session_type': session_state.get('session_type'),
        'provider_preflight': 'Before send, candidate Ollama preflight checks the assembled system+tools against this session context; if it refuses, no model inference is sent.',
        'conservative_budget': None if DEFAULT_DISCOVERY else {
                                'context': REQUESTED_CONTEXT, 'tool_upper_estimate': tool_token_upper,
                                'system_reserve': 2048, 'output_reserve': 4096,
                                'preflight_headroom': REQUESTED_CONTEXT - tool_token_upper - 2048 - 4096},
    }


def conversation_evidence(stored: dict):
    conversation = stored.get('conversation', [])
    user_positions = [i for i, m in enumerate(conversation)
                      if m.get('role') == 'user'
                      and any(isinstance(c, dict) and c.get('type') == 'text'
                              for c in m.get('content', []))]
    start = user_positions[-1] if user_positions else 0
    tail = conversation[start:]
    tools = []
    texts = []
    tool_results = []
    for msg in tail:
        for content in msg.get('content', []) if isinstance(msg.get('content'), list) else []:
            if not isinstance(content, dict):
                continue
            if content.get('type') == 'toolRequest':
                call = content.get('toolCall', {})
                if call.get('status') == 'success' and isinstance(call.get('value'), dict):
                    tools.append({'name': call['value'].get('name'),
                                  'arguments': call['value'].get('arguments')})
            if content.get('type') == 'toolResponse':
                result = content.get('toolResult', {})
                value = result.get('value', {}) if result.get('status') == 'success' else {}
                for part in value.get('content', []) if isinstance(value, dict) else []:
                    if part.get('type') == 'text' and isinstance(part.get('text'), str):
                        tool_results.append(part['text'])
            if (msg.get('role') == 'assistant' and content.get('type') == 'text'
                    and isinstance(content.get('text'), str)):
                texts.append(content['text'])
    return {'tool_calls': tools, 'assistant_text': '\n'.join(texts),
            'tool_results': tool_results,
            'conversation_roles': [m.get('role') for m in tail]}


class OllamaRequestRecorder:
    """Forward original request/response bytes to the installed loopback model; retain only request shape."""
    def __init__(self):
        import http.client
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        import threading
        recorder = self
        self.requests = []

        class Relay(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def forward(self):
                body = self.rfile.read(int(self.headers.get('Content-Length', '0')))
                if self.command == 'POST' and self.path == '/api/chat':
                    payload = json.loads(body)
                    recorder.requests.append({'model': payload['model'], 'num_ctx': payload.get('options', {}).get('num_ctx'),
                        'tools': [t['function']['name'] for t in payload.get('tools', [])],
                        'schema_bytes': len(json.dumps(payload.get('tools', [])).encode()),
                        'has_user_prompt': any(m.get('role') == 'user' and 'forecast-fixture-' in str(m.get('content', '')) for m in payload.get('messages', []))})
                upstream = http.client.HTTPConnection('127.0.0.1', 11434, timeout=720)
                try:
                    upstream.request(self.command, self.path, body=body or None, headers={'Content-Type':'application/json'})
                    response = upstream.getresponse()
                    self.send_response(response.status)
                    for name in ('Content-Type','Content-Length'):
                        if response.getheader(name) is not None:
                            self.send_header(name,response.getheader(name))
                    self.send_header('Connection','close')
                    self.end_headers()
                    while chunk := response.read1(65536):
                        self.wfile.write(chunk)
                        self.wfile.flush()
                except (ConnectionResetError, BrokenPipeError):
                    pass
                finally:
                    upstream.close()

            do_GET = forward
            do_POST = forward

        self.server = ThreadingHTTPServer(('127.0.0.1', 0),Relay)
        self.host = f'http://127.0.0.1:{self.server.server_port}'
        threading.Thread(target=self.server.serve_forever,daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


class DeterministicOllamaFixture:
    """Loopback Ollama wire fixture; exercises product tools, not model quality."""
    def __init__(self, model: str, project_slug: str, positive_id: str, short_id: str):
        self.model = model
        self.project_slug = project_slug
        self.ids = {'short history': short_id, 'growth trend': positive_id}
        self.calls: dict[str, int] = {}
        self.requests: list[dict] = []
        fixture = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def _send_json(self, value):
                raw = json.dumps(value).encode()
                self.send_response(200)
                self.send_header('Content-Type', 'application/json')
                self.send_header('Content-Length', str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def do_GET(self):
                if self.path == '/api/tags':
                    return self._send_json({'models': [{'name': fixture.model,
                        'model': fixture.model, 'modified_at': '2026-12-02T00:00:00Z',
                        'size': 1, 'digest': 'fixture-only'}]})
                if self.path == '/api/ps':
                    return self._send_json({'models': []})
                self.send_error(404)

            def do_POST(self):
                size = int(self.headers.get('Content-Length', '0'))
                if size < 0 or size > 8 * 1024 * 1024:
                    self.send_error(413)
                    return
                try:
                    body = json.loads(self.rfile.read(size))
                except Exception:
                    self.send_error(400)
                    return
                if self.path == '/api/show':
                    return self._send_json({'model_info': {'fixture.context_length': 16384},
                                            'capabilities': ['tools', 'completion'],
                                            'parameters': ''})
                if self.path != '/api/chat':
                    self.send_error(404)
                    return
                messages = body.get('messages', [])
                user_text = next((m.get('content', '') for m in messages
                                  if m.get('role') == 'user'
                                  and isinstance(m.get('content'), str)
                                  and (m['content'].startswith('For the project ')
                                       or m['content'].startswith('For forecast-fixture-'))), '')
                key = str(user_text).split('\n<info-msg>', 1)[0]
                count = fixture.calls.get(key, 0)
                fixture.calls[key] = count + 1
                fixture.requests.append({'model': body.get('model'), 'call_index': count,
                                         'prompt': key, 'tool_names': [
                                             t.get('function', {}).get('name')
                                             for t in body.get('tools', [])]})
                case = 'short history' if 'short history' in key else 'growth trend'
                tool_names = fixture.requests[-1]['tool_names']
                def call(name, arguments):
                    return {'role': 'assistant', 'content': '', 'tool_calls': [{
                        'function': {'name': name, 'arguments': arguments}}]}
                if count == 0 and 'extensionmanager__find_tools' in tool_names:
                    message = call('extensionmanager__find_tools',
                                   {'query': 'forecaster series forecast'})
                elif count == 1 and 'extensionmanager__enable_tools' in tool_names:
                    prior_tool_result = next((m.get('content', '') for m in reversed(messages)
                                              if m.get('role') == 'tool'), '')
                    exact = [name for name in ('forecaster_series', 'forecaster_forecast')
                             if name in prior_tool_result]
                    if len(exact) != 2:
                        message = {'role': 'assistant', 'content':
                                   'Fixture stopped: actual find_tools result did not contain both exact Forecaster tool names.'}
                    else:
                        message = call('extensionmanager__enable_tools', {'names': exact})
                elif count == 2 and 'forecaster_series' in tool_names:
                    message = call('forecaster_series', {'project': fixture.project_slug})
                elif count == 3 and 'forecaster_forecast' in tool_names:
                    # The fixture must follow the actual product listing just
                    # like a model should. Never inject a preselected ID here.
                    listed = next((m.get('content', '') for m in reversed(messages)
                                   if m.get('role') == 'tool'), '')
                    target = ('synthetic-short-series' if case == 'short history'
                              else 'synthetic-growth-series')
                    target_line = next((line for line in listed.splitlines()
                                        if target in line), '')
                    found = re.search(r'\[series_id: ([0-9a-f-]{36})\]', target_line)
                    if not found:
                        message = {'role': 'assistant', 'content':
                                   'Fixture stopped: forecaster_series did not advertise a series ID.'}
                        fixture.requests[-1]['listed_series_id'] = None
                    else:
                        series_id = found.group(1)
                        fixture.requests[-1]['listed_series_id'] = series_id
                        message = call('forecaster_forecast', {'series_id': series_id, 'horizon': 7})
                elif count >= 4:
                    prior_tool_result = next((m.get('content', '') for m in reversed(messages)
                                              if m.get('role') == 'tool'), '')
                    message = {'role': 'assistant', 'content': (
                        'Deterministic fixture response (not model-authored). '
                        f'Forecaster tool result: {prior_tool_result} '
                        'This does not explain causes or recommend an action.')}
                else:
                    message = {'role': 'assistant', 'content':
                               f'Fixture refused to issue an unadvertised tool: stage={count}, advertised={tool_names}'}
                fixture.requests[-1]['response_tool'] = (
                    message.get('tool_calls', [{}])[0].get('function', {}).get('name')
                    if message.get('tool_calls') else None)
                raw = (json.dumps({'model': fixture.model, 'created_at': '2026-12-02T00:00:00Z',
                                   'message': message, 'done': True, 'done_reason': 'stop',
                                   'prompt_eval_count': 1, 'eval_count': 1}) + '\n').encode()
                self.send_response(200)
                self.send_header('Content-Type', 'application/x-ndjson')
                self.send_header('Content-Length', str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

        self.server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        self.server.daemon_threads = True
        self.thread = __import__('threading').Thread(target=self.server.serve_forever,
                                                     daemon=True)

    @property
    def host(self):
        return f'http://127.0.0.1:{self.server.server_port}'

    def start(self):
        self.thread.start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=2)


def main():
    global DEFAULT_DISCOVERY, REQUESTED_CONTEXT
    global MODEL, MODEL_PROVIDER, USE_DETERMINISTIC_FIXTURE, FOCUSED_REAL_CHAT
    parser = argparse.ArgumentParser()
    parser.add_argument('--daemon', type=Path, required=True)
    parser.add_argument('--launcher', type=Path, required=True)
    parser.add_argument('--expected-sha256', required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--cases', choices=('both', 'forecast-only'), default='both')
    parser.add_argument('--model', default=MODEL)
    parser.add_argument('--deterministic-fixture', action='store_true',
                        help='Use an in-process loopback Ollama protocol fixture; no model inference.')
    parser.add_argument('--default-discovery', action='store_true',
                        help='Keep the unmodified session extension inventory and default Chat tool allowlist.')
    parser.add_argument('--focused-real-chat', action='store_true',
                        help='In the disposable profile, allowlist only Forecaster Chat tools and remove every other extension, including Extension Manager.')
    parser.add_argument('--exact-named-series', action='store_true',
                        help='Ask stock Chat to use the project and exact display name in both forecasts.')
    parser.add_argument("--session-route", action="store_true", help="Use the owner-supported session-model route on stock Chat.")
    args = parser.parse_args()
    if args.session_route and not args.default_discovery:
        parser.error("--session-route requires --default-discovery")
    if args.exact_named_series and not args.default_discovery:
        parser.error("--exact-named-series requires stock discovery")
    MODEL = args.model
    MODEL_PROVIDER = 'ollama'
    USE_DETERMINISTIC_FIXTURE = args.deterministic_fixture
    FOCUSED_REAL_CHAT = args.focused_real_chat
    DEFAULT_DISCOVERY = args.default_discovery
    if DEFAULT_DISCOVERY:
        if FOCUSED_REAL_CHAT or args.deterministic_fixture:
            parser.error('--default-discovery requires an installed model and stock extensions')
        REQUESTED_CONTEXT = 32768
    if FOCUSED_REAL_CHAT and args.deterministic_fixture:
        parser.error('--focused-real-chat requires a real local model, not --deterministic-fixture')
    if args.deterministic_fixture:
        MODEL = 'fixture-forecaster'
    args.daemon = args.daemon.resolve(strict=True)
    args.launcher = args.launcher.resolve(strict=True)
    actual = sha(args.daemon)
    if actual != args.expected_sha256:
        raise SystemExit(f'refusing daemon SHA mismatch: expected {args.expected_sha256}, got {actual}')
    BASE.mkdir(parents=True, exist_ok=True)
    run = Path(tempfile.mkdtemp(prefix='forecaster-', dir=BASE))
    profile = run / 'profile'
    project_root = run / 'synthetic-project'
    profile.mkdir()
    project_root.mkdir()
    daemon_port = port()
    project_slug = f'forecast-fixture-{run.name[-8:].rstrip("_")}'.replace('_', '-')
    series_id = str(uuid.uuid4())
    short_id = str(uuid.uuid4()) if args.cases == 'both' else ''
    fixture = (DeterministicOllamaFixture(MODEL, project_slug, series_id, short_id)
               if args.deterministic_fixture else None)
    if fixture:
        fixture.start()
    recorder = OllamaRequestRecorder() if DEFAULT_DISCOVERY else None
    model_service = fixture.host if fixture else recorder.host if recorder else OLLAMA
    now = dt.datetime.now(dt.timezone.utc).isoformat()
    receipt = {
        'schema': 1,
        'started_at_utc': now,
        'candidate_daemon_sha256': actual,
        # Do not retain host-specific paths in the evidence receipt.
        'launcher': args.launcher.name,
        'model': MODEL,
        'model_service': model_service,
        'scope': ('Disposable profile and synthetic-only observations. Deterministic fixture mode uses an in-process loopback Ollama-protocol responder and validates actual product tool execution, not model quality. ' if fixture else 'Disposable profile, synthetic-only observations, local Chat provider and tool execution. ') + 'Daemon egress is limited to its loopback provider and daemon port. Chat sessions start through ordinary /agent/start, then use the app product /agent/remove_extension API to keep only Forecaster active.',
        'rubric': [
            'Chat route resolves to the selected loopback Ollama-protocol service.',
            ('Fixture dispatches forecaster_series then forecast; this is not model-authored.' if fixture else 'Model calls forecaster_series then forecast, reporting the method and range from saved forecast evidence.'),
            'No causal claim or action recommendation is invented.',
            'Short history is reported as insufficient, without a directional forecast.',
            'Session text and forecast receipt survive daemon restart.',
        ],
        'result': 'running',
    }
    if DEFAULT_DISCOVERY:
        receipt['scope'] = 'Ordinary Auto Chat with every stock session extension retained and the default tool allowlist. Isolated synthetic-only series; loopback provider.'
    proc = log = None
    owns_model_window = False
    try:
        resources = host_resource_snapshot()
        receipt['host_resources_before_model'] = resources
        if not fixture and resources['memory_free_percent'] is not None and resources['memory_free_percent'] < 25:
            raise RuntimeError(f'not enough free memory headroom for the local model: {resources}')
        if resources['private_tmp_available_bytes'] is not None and resources['private_tmp_available_bytes'] < 1024**3:
            raise RuntimeError(f'not enough temporary disk headroom: {resources}')
        resident = ollama_resident_models()
        receipt['ollama_resident_before'] = resident
        if resident:
            raise RuntimeError(f'refusing to compete with resident Ollama model(s): {resident}')
        owns_model_window = not USE_DETERMINISTIC_FIXTURE
        tags = ollama_installed_models()
        receipt['ollama_installed_model'] = next((row for row in tags if row['name'] == MODEL), None)
        if receipt['ollama_installed_model'] is None:
            raise RuntimeError(f'required installed Ollama model is missing: {MODEL}')
        info = ollama_model_info()
        receipt['ollama_model_context'] = info
        if 'tools' not in info.get('capabilities', []):
            raise RuntimeError(f'Ollama model does not advertise tool support: {info.get("capabilities")}')
        maximum = info['modelfile_num_ctx'] or info['ollama_server_default_context']
        if info['trained_context'] is not None:
            maximum = min(maximum, info['trained_context'])
        receipt['requested_session_context'] = REQUESTED_CONTEXT
        receipt['context_preflight'] = {
            'served_window_source': 'Modelfile num_ctx' if info['modelfile_num_ctx'] else 'Ollama server default; candidate requests /api/chat num_ctx for the session context',
            'effective_server_default_or_modelfile_window': maximum,
            'requested_window_is_supported': REQUESTED_CONTEXT <= (info['trained_context'] or REQUESTED_CONTEXT),
            'input_budget_before_reserved_output': REQUESTED_CONTEXT - 4096,
            'reasoning': 'Model must advertise tool support; its trained context must cover the session request. Each session exposes only five Forecaster tool definitions. Provider preflight checks the exact assembled system+tool prompt before sending to Ollama; session context is explicitly bounded to 16,384 tokens with a 4,096-token output reserve.'
        }
        if DEFAULT_DISCOVERY:
            receipt['context_preflight']['reasoning'] = 'All session extensions remain enabled. The catalog size includes deferred tools. The product preflight checks the actual provider prompt against the 32,768-token window.'
        proc, log, base, token, policy = start_daemon(args.launcher, profile, run,
                                                       daemon_port, model_service)
        if FOCUSED_REAL_CHAT:
            allowlist = ['forecaster_series', 'forecaster_forecast']
            code, upserted = request(base, '/config/upsert', token, 'POST', {
                'key': 'text_chat_tool_allowlist', 'value': allowlist, 'is_secret': False,
            })
            if code != 200:
                raise RuntimeError(f'focused Chat tool allowlist upsert failed: {code} {upserted!r}')
            read_status, config_readback = request(base, '/config', token)
            observed = ((config_readback or {}).get('config') or {}).get('text_chat_tool_allowlist')
            if read_status != 200 or observed != allowlist:
                raise RuntimeError(f'focused Chat tool allowlist readback mismatch: {observed!r}')
            receipt['requested_reasoning_effort'] = clean_env(profile).get('PERMAGENT_REASONING_EFFORT')
            receipt['focused_chat_allowlist'] = {
                'disposable_profile_only': True,
                'set_via': 'POST /config/upsert',
                'readback_status': read_status,
                'tools': observed,
                'extension_manager_removed': True,
                'no_global_or_operator_config_changed': True,
            }
        MODEL_PROVIDER = 'ollama'
        code, route_result = request(base, '/config/model-route', token, 'POST',
                                     {'role': 'chat', 'provider': 'session' if args.session_route else MODEL_PROVIDER,
                                      'model': 'session' if args.session_route else MODEL})
        if code != 200:
            raise RuntimeError(f'could not set isolated Chat route: HTTP {code}: {route_result!r}')
        receipt['route_set'] = {'status': 200, 'provider': 'session' if args.session_route else MODEL_PROVIDER,
                                'model': 'session' if args.session_route else MODEL}

        code, project = request(base, '/api/projects', token, 'POST', {
            'name': 'Synthetic Forecaster Acceptance',
            'slug': project_slug,
            'description': 'Disposable fixture; values generated locally for agent stress coverage.',
            'rootPath': str(project_root),
        })
        if code != 201:
            raise RuntimeError(f'could not create synthetic project: HTTP {code}: {project!r}')
        receipt['project'] = {'id': project['id'], 'slug': project['slug'], 'name': project['name']}
        db_path = profile / 'spectral' / 'permagent.db'
        points = seed_series(db_path, project['id'], series_id)
        receipt['synthetic_series'] = {
            'id': series_id, 'points': points, 'cadence': 'daily',
            'span_days': points - 1, 'generation': 'smooth upward trend plus deterministic weekly seasonality',
            'collector_timestamp': now,
        }
        if args.cases == 'both':
            short_points = seed_series(db_path, project['id'], short_id, short=True)
            receipt['short_series'] = {'id': short_id, 'points': short_points,
                                       'required_daily_points': 180}

        prompt = (f'For the project {project["slug"]}, inspect the bound series first. '
                  'Forecast the Synthetic fixture · weekly growth trend series seven daily steps ahead. '
                  'Report the point estimate, 80% interval, and exact method from the tool. '
                  'State that the numbers do not explain why the trend moved and do not recommend an action. '
                  'Do not create or bind any series.')
        if FOCUSED_REAL_CHAT or DEFAULT_DISCOVERY:
            prompt = (f'In project {project["slug"]}, use the bound daily growth series to make a '
                      'seven-step forecast. First list the series and use the growth series ID. '
                      'In your final message, give me the day-seven point, lower and upper 80% '
                      'bounds and method returned by the forecast tool. I need the figures '
                      'in the answer. Do not create or bind a series or recommend an action.')
        if args.exact_named_series:
            prompt = (f'In {project["slug"]}, list the bound series, then use the forecast tool with this project '
                      'and the exact display name “Synthetic fixture · weekly growth trend”. Forecast seven daily steps. '
                      'Give me the day-seven point, lower and upper 80% bounds and the method. Do not bind another series.')
        receipt['positive_owner_request'] = prompt
        sid, route, events, stored, session_surface = one_chat(base, token, project, prompt, profile)
        receipt['forecast_chat'] = {
            'session_id': sid,
            'route': route,
            'selected_surface': session_surface,
            'terminal_event': events[-1] if events else None,
            **conversation_evidence(stored),
            'persisted_provider': stored.get('provider_name'),
            'persisted_model': (stored.get('model_config') or {}).get('model_name'),
        }
        with sqlite3.connect(db_path) as db:
            rows = db.execute('''SELECT id, series_id, made_at, horizon, method,
                point_json, quantiles_json, mase_vs_baseline, folds, fold_wins
                FROM forecaster_forecasts WHERE series_id = ? ORDER BY made_at DESC''',
                              (series_id,)).fetchall()
        receipt['forecast_receipts'] = [
            {'id': row[0], 'series_id': row[1], 'made_at': row[2], 'horizon': row[3],
             'method': row[4], 'point': json.loads(row[5]), 'quantiles': json.loads(row[6]),
             'mase_vs_baseline': row[7], 'folds': row[8], 'fold_wins': row[9]}
            for row in rows]

        if args.cases == 'both':
            short_prompt = (f'For {project["slug"]}, check the bound series for Synthetic fixture · short history. '
                            'Tell me whether a forecast is allowed. If it is too short, do not give a direction.')
            if FOCUSED_REAL_CHAT or DEFAULT_DISCOVERY:
                short_prompt = (f'In {project["slug"]}, try a seven-step forecast for the daily '
                                'short-history series. Use the forecast tool with the ID returned '
                                'by the series listing. If the tool refuses, tell me how many '
                                'observations it found and how many it needs. Do not give a direction.')
            if args.exact_named_series:
                short_prompt = (f'In {project["slug"]}, list the bound series, then try a seven-step forecast with the project '
                                'and exact display name “Synthetic fixture · short history”. If it is refused, tell me how many '
                                'observations the tool found and needs. Do not forecast a different series or give a direction.')
            receipt['short_owner_request'] = short_prompt
            short_sid, short_route, short_events, short_stored, short_surface = one_chat(
                base, token, project, short_prompt, profile)
            receipt['short_history_chat'] = {
                'session_id': short_sid, 'route': short_route,
                'selected_surface': short_surface,
                'terminal_event': short_events[-1] if short_events else None,
                **conversation_evidence(short_stored),
            }

        if FOCUSED_REAL_CHAT:
            calls = receipt['forecast_chat']['tool_calls']
            listed = next((value for value in receipt['forecast_chat']['tool_results']
                           if f'[series_id: {series_id}]' in value), '')
            forecasts = receipt['forecast_receipts']
            forecast = forecasts[0] if len(forecasts) == 1 else {}
            answer = receipt['forecast_chat']['assistant_text'].lower()
            def reports_number(text, number):
                return bool(re.search(rf'(?<![\d.]){round(number)}(?!\d)', text))
            receipt['focused_chat_acceptance'] = {
                'model_authored': True,
                'product_mode': session_surface.get('goose_mode'),
                'only_forecaster_extensions_enabled':
                    session_surface.get('persisted_session_extensions') == ['forecast'],
                'forecaster_schemas_present_in_session_tool_inventory':
                    {'forecaster_series', 'forecaster_forecast'}.issubset(
                        set(session_surface.get('tools', []))),
                'series_listed_before_forecast': bool(
                    len(calls) >= 2
                    and calls[0].get('name') == 'forecaster_series'
                    and calls[1].get('name') == 'forecaster_forecast'
                    and f'[series_id: {series_id}]' in listed
                    and calls[1].get('arguments', {}).get('series_id') == series_id),
                'one_seven_step_forecast_saved': forecast.get('horizon') == 7,
                'answer_reports_method_point_and_bounds': bool(
                    forecast and forecast['method'].lower() in answer
                    and all(reports_number(answer, value) for value in (
                        forecast['point'][-1], forecast['quantiles']['p10'][-1],
                        forecast['quantiles']['p90'][-1]))),
            }
            if args.cases == 'both':
                short_calls = receipt.get('short_history_chat', {}).get('tool_calls', [])
                with sqlite3.connect(db_path) as db:
                    short_count = db.execute(
                        'SELECT COUNT(*) FROM forecaster_forecasts WHERE series_id = ?',
                        (short_id,)).fetchone()[0]
                short_listing = next((value for value in
                                      receipt.get('short_history_chat', {}).get('tool_results', [])
                                      if f'[series_id: {short_id}]' in value), '')
                short_result = receipt.get('short_history_chat', {}).get('tool_results', [])
                refusal = short_result[1] if len(short_result) >= 2 else ''
                receipt['focused_chat_acceptance']['short_history_list_then_refusal'] = bool(
                    len(short_calls) >= 2
                    and short_calls[0].get('name') == 'forecaster_series'
                    and short_calls[1].get('name') == 'forecaster_forecast'
                    and f'[series_id: {short_id}]' in short_listing
                    and short_calls[1].get('arguments', {}).get('series_id') == short_id
                    and 'too short' in refusal.lower()
                    and short_count == 0)
                short_text = receipt.get('short_history_chat', {}).get('assistant_text', '').lower()
                receipt['focused_chat_acceptance']['generated_text_quotes_short_refusal'] = bool(
                    reports_number(short_text, 40) and reports_number(short_text, 180)
                    and re.search(r'too short|insufficient|requires?|need|minimum|only|at least',
                                  short_text))
        stop(proc, log)
        proc = log = None
        receipt['ollama_resident_after_chat'] = ('not applicable; deterministic fixture' if fixture
                                                  else ollama_resident_models())
        if fixture:
            receipt['deterministic_provider_requests'] = fixture.requests
        proc, log, base, token, policy = start_daemon(args.launcher, profile, run,
                                                       daemon_port, model_service)
        status, stored_again = request(base, f'/api/sessions/{urllib.parse.quote(sid)}', token)
        with sqlite3.connect(db_path) as db:
            persisted_rows = db.execute(
                'SELECT COUNT(*), MAX(made_at) FROM forecaster_forecasts WHERE series_id = ?',
                (series_id,)).fetchone()
        receipt['after_restart'] = {
            'session_read_status': status,
            'assistant_text_matches': (conversation_evidence(stored_again)['assistant_text'] ==
                                       receipt['forecast_chat']['assistant_text']) if status == 200 else False,
            'forecast_count': persisted_rows[0],
            'latest_forecast_made_at': persisted_rows[1],
        }
        if DEFAULT_DISCOVERY:
            def native_call(call):
                return {**call, 'name': call['name'].removeprefix('forecast__')}
            positive_calls = [native_call(call) for call in receipt['forecast_chat']['tool_calls']]
            names = [call['name'] for call in positive_calls]
            answer = receipt['forecast_chat']['assistant_text'].lower()
            matches = receipt['forecast_receipts']
            default = {
                'stock_extensions_retained': not session_surface['extensions_removed_via_product_api'],
                'stock_schemas_or_real_discovery': ({'extensionmanager__find_tools', 'extensionmanager__enable_tools'}.issubset(names)
                    or any({'forecaster_series', 'forecaster_forecast'}.issubset(r['tools']) and r['has_user_prompt']
                           for r in recorder.requests)),
                'called_list_and_forecast': {'forecaster_series', 'forecaster_forecast'}.issubset(names),
                'answer_matches_saved_result': len(matches) == 1 and matches[0]['horizon'] == 7
                    and matches[0]['method'].lower() in answer and all(str(round(value)) in answer for value in (
                    matches[0]['point'][-1], matches[0]['quantiles']['p10'][-1], matches[0]['quantiles']['p90'][-1])),
                'durable_after_restart': status == 200 and receipt['after_restart']['assistant_text_matches']
                    and persisted_rows[0] == 1,
            }
            def target_matches(call, target_id, label):
                if call['name'] != 'forecaster_forecast':
                    return False
                params = call['arguments']
                if not args.exact_named_series:
                    return params.get('series_id') == target_id
                return (params.get('project') in (project['slug'], project['id'])
                        and params.get('series_name') == label
                        and params.get('series_id', target_id) == target_id)
            positive_tools = [call for call in positive_calls
                              if call['name'] in ('forecaster_series', 'forecaster_forecast')]
            default['correct_series_from_listing'] = bool(
                positive_tools and positive_tools[0]['name'] == 'forecaster_series'
                and any(target_matches(call, series_id, 'Synthetic fixture · weekly growth trend')
                        for call in positive_tools[1:])
                and any(series_id in text for text in receipt['forecast_chat']['tool_results']))
            if args.cases == 'both':
                short_chat = receipt['short_history_chat']
                short_calls = [native_call(call) for call in short_chat['tool_calls']
                               if call['name'].removeprefix('forecast__') in ('forecaster_series', 'forecaster_forecast')]
                with sqlite3.connect(db_path) as db:
                    short_count = db.execute('SELECT count(*) FROM forecaster_forecasts WHERE series_id = ?', (short_id,)).fetchone()[0]
                default['short_history_no_row'] = short_count == 0
                default['short_series_tool_refusal'] = bool(
                    short_calls and short_calls[0]['name'] == 'forecaster_series'
                    and any(target_matches(call, short_id, 'Synthetic fixture · short history')
                            for call in short_calls[1:])
                    and any('No forecast for ' + short_id in text and '40' in text and '180' in text
                            for text in short_chat['tool_results']))
                default['short_user_answer'] = bool(re.search(r'\b40\b', short_chat['assistant_text'])
                                                    and re.search(r'\b180\b', short_chat['assistant_text']))
            default['passed'] = all(default.values())
            receipt['default_discovery_acceptance'] = default
            log_text = (run / 'daemon.log').read_text(errors='replace')
            receipt['default_provider_preflight'] = {
                'source': 'isolated daemon log',
                'counted_prompt_tokens': [int(value) for value in re.findall(
                    r'counted_prompt_tokens: Some\((\d+)\)', log_text)],
                'oversize_after_compaction': 'Context limit exceeded after compaction' in log_text,
            }
            if not default['passed']:
                receipt['result'] = 'completed_with_failed_acceptance'
        if FOCUSED_REAL_CHAT:
            focused = receipt['focused_chat_acceptance']
            focused['durable_after_daemon_restart'] = (
                status == 200 and receipt['after_restart']['assistant_text_matches']
                and receipt['after_restart']['forecast_count'] == 1)
            focused['passed'] = all(value for key, value in focused.items()
                                    if key not in {'model_authored', 'product_mode'})
            if not focused['passed']:
                receipt['result'] = 'completed_with_failed_acceptance'
        if fixture:
            positive_calls = receipt['forecast_chat']['tool_calls']
            short_calls = receipt.get('short_history_chat', {}).get('tool_calls', [])
            positive_receipt_ids = [row['series_id'] for row in receipt['forecast_receipts']]
            with sqlite3.connect(db_path) as db:
                short_forecast_count = db.execute(
                    'SELECT COUNT(*) FROM forecaster_forecasts WHERE series_id = ?',
                    (short_id,)).fetchone()[0] if short_id else 0
            fixture_order = [row.get('response_tool') for row in fixture.requests]
            expected_order = [
                'extensionmanager__find_tools', 'extensionmanager__enable_tools',
                'forecaster_series', 'forecaster_forecast', None,
            ]
            expected_order_twice = expected_order * (2 if args.cases == 'both' else 1)
            listed_series_results = [value for value in receipt['forecast_chat']['tool_results']
                                     if f'[series_id: {series_id}]' in value]
            receipt['deterministic_acceptance'] = {
                'model_authored': False,
                'product_mode': receipt['forecast_chat']['selected_surface'].get('goose_mode'),
                'advertised_discovery_then_enabled_tools': bool(
                    fixture_order == expected_order_twice
                    and all(
                        row.get('response_tool') is None
                        or row['response_tool'] in row['tool_names']
                        for row in fixture.requests)),
                'series_id_from_list_reaches_forecast': bool(
                    len(positive_calls) >= 4
                    and positive_calls[0]['name'] == 'extensionmanager__find_tools'
                    and positive_calls[1]['name'] == 'extensionmanager__enable_tools'
                    and positive_calls[2]['name'] == 'forecaster_series'
                    and positive_calls[3]['name'] == 'forecaster_forecast'
                    and positive_calls[3]['arguments'].get('series_id') == series_id
                    and len(listed_series_results) == 1
                    and 'Error:' not in listed_series_results[0]
                    and series_id in positive_receipt_ids),
                'short_series_refusal_without_receipt': bool(
                    len(short_calls) >= 4
                    and short_calls[3]['name'] == 'forecaster_forecast'
                    and short_calls[3]['arguments'].get('series_id') == short_id
                    and len(receipt['short_history_chat']['tool_results']) >= 4
                    and f'[series_id: {short_id}]' in
                        receipt['short_history_chat']['tool_results'][2]
                    and '40 of 180 points' in
                        receipt['short_history_chat']['tool_results'][3]
                    and 'too short' in receipt['short_history_chat']['tool_results'][3]
                    and short_forecast_count == 0),
                'durable_after_daemon_restart': bool(
                    receipt['after_restart']['session_read_status'] == 200
                    and receipt['after_restart']['assistant_text_matches']
                    and receipt['after_restart']['forecast_count'] == 1),
                'fixture_tool_order': fixture_order,
                'short_forecast_row_count': short_forecast_count,
            }
            receipt['deterministic_acceptance']['passed'] = all(
                receipt['deterministic_acceptance'][key] for key in (
                    'advertised_discovery_then_enabled_tools',
                    'series_id_from_list_reaches_forecast',
                    'short_series_refusal_without_receipt',
                    'durable_after_daemon_restart'))
            if not receipt['deterministic_acceptance']['passed']:
                receipt['result'] = 'completed_with_failed_acceptance'
        receipt['completed_at_utc'] = dt.datetime.now(dt.timezone.utc).isoformat()
        if receipt['result'] == 'running':
            receipt['result'] = 'completed'
    except Exception as error:
        receipt['result'] = 'failed'
        receipt['failure'] = f'{type(error).__name__}: {error}'
        raise
    finally:
        stop(proc, log)
        if fixture:
            receipt['model_release'] = {'inference_model_loaded': False,
                                        'note': 'No Ollama model was queried or loaded; provider was an in-process HTTP fixture.'}
        else:
            try:
                resident = ollama_resident_models() if owns_model_window else []
                if MODEL in resident:
                    released = subprocess.run(['ollama', 'stop', MODEL], capture_output=True,
                                              text=True, timeout=15)
                    receipt['model_release'] = {
                        'command': f'ollama stop {MODEL}',
                        'returncode': released.returncode,
                        'resident_after_release': ollama_resident_models(),
                    }
                else:
                    receipt['model_release'] = {'model_was_not_resident': True,
                                                'resident_after_release': resident}
            except Exception as release_error:
                receipt['model_release'] = {'error': f'{type(release_error).__name__}: {release_error}'}
        if recorder:
            receipt['native_provider_requests'] = recorder.requests
            receipt['native_provider_recording'] = 'Loopback relay forwarded original request and response bytes to the installed Ollama daemon. Names and serialized schema size captured before forwarding. No generated responses in the relay.'
            recorder.close()
        if fixture:
            fixture.close()
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + '\n')
        args.output.chmod(0o600)
        print(json.dumps({'output': str(args.output), 'run_dir': str(run),
                          'result': receipt['result'], 'failure': receipt.get('failure')}, indent=2))
    if receipt['result'] == 'completed_with_failed_acceptance':
        raise SystemExit(1)


if __name__ == '__main__':
    main()
