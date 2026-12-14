#!/usr/bin/env python3
"""Deterministic ordinary-Chat acceptance for lesson persistence and Learn Next."""
from __future__ import annotations

import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

DAEMON = Path('/private/tmp/permagent-agent-validation/permagentd')
LAUNCHER = Path('/private/tmp/permagent-agent-validation/launch')
EXPECTED_DAEMON_SHA256 = '5581a906c946eb030377d0aacd0446dbe223d6bef60736173c7e566b84cdefc3'
MODEL_ALIAS = 'onboarding-local-fixture'
BRAIN = 'brain'
NEXT_PROMPT = 'I have not used Brain yet — walk me through it and show me how it works.'
FOLLOWUP_PROMPT = 'What should I try next?'


def sha(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open('rb') as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return int(sock.getsockname()[1])


def api(base: str, path: str, token: str | None = None, method: str = 'GET', body=None, timeout=60):
    headers = {}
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
                    # The daemon's liveness endpoint is intentionally plain text.
                    payload = raw.decode('utf-8', errors='replace')
            return response.status, payload
    except urllib.error.HTTPError as exc:
        raw = exc.read()
        try:
            payload = json.loads(raw) if raw else None
        except Exception:
            payload = None
        return exc.code, payload


def read_events(base: str, session_id: str, token: str, timeout: int = 90):
    connection = http.client.HTTPConnection('127.0.0.1', int(urllib.parse.urlparse(base).port), timeout=timeout)
    target = f'/sessions/{urllib.parse.quote(session_id)}/events?token={urllib.parse.quote(token)}'
    connection.request('GET', target, headers={'Accept': 'text/event-stream'})
    response = connection.getresponse()
    if response.status != 200:
        connection.close()
        raise RuntimeError(f'session event stream returned HTTP {response.status}')
    events, lines = [], []
    deadline = time.monotonic() + timeout
    try:
        while time.monotonic() < deadline:
            line = response.readline()
            if not line:
                break
            text = line.decode('utf-8', errors='replace').rstrip('\r\n')
            if not text:
                if lines:
                    event = json.loads('\n'.join(lines))
                    events.append(event)
                    if event.get('type') in {'Finish', 'Error'}:
                        return events
                    lines.clear()
            elif text.startswith('data:'):
                lines.append(text[5:].lstrip())
        raise RuntimeError('chat did not finish before timeout')
    finally:
        connection.close()


def stop_group(process):
    if process is None or process.poll() is not None:
        return
    os.killpg(process.pid, signal.SIGTERM)
    try:
        process.wait(timeout=12)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait(timeout=5)


class DeterministicProvider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def send_json(self, status, value):
        raw = json.dumps(value).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        if self.path.rstrip('/') != '/v1/models':
            self.send_error(404)
            return
        self.send_json(200, {'object': 'list', 'data': [{'id': MODEL_ALIAS, 'object': 'model'}]})

    def do_POST(self):
        if self.path.rstrip('/') != '/v1/chat/completions':
            self.send_error(404)
            return
        size = int(self.headers.get('Content-Length', '0'))
        if not 0 < size <= 2_000_000:
            self.send_error(413)
            return
        try:
            request = json.loads(self.rfile.read(size))
        except Exception:
            self.send_error(400)
            return
        if request.get('model') != MODEL_ALIAS or request.get('stream') is True:
            self.send_error(400)
            return
        messages = request.get('messages', [])
        tools = request.get('tools', [])
        tool_names = [tool.get('function', {}).get('name') for tool in tools if isinstance(tool, dict)]
        system = '\n'.join(str(m.get('content', '')) for m in messages if m.get('role') == 'system')
        nudge = ''
        if 'Onboarding nudge' in system:
            nudge = system.split('Onboarding nudge', 1)[1].split('\n\n', 1)[0]
        nudge_match = re.search(r'\*\*([^*]{1,80})\*\*', nudge)
        nudge_target = nudge_match.group(1) if nudge_match else None
        has_tool_result = any(m.get('role') == 'tool' for m in messages)
        self.server.requests.append({
            'toolNames': sorted(name for name in tool_names if isinstance(name, str)),
            'messageCount': len(messages),
            'hasToolResult': has_tool_result,
            'onboardingNudgePresent': bool(nudge),
            'nudgeMentionsBrain': '**Brain**' in nudge,
            'nudgeMentionsProjects': '**Projects**' in nudge,
            'nudgeMentionsOther': bool(nudge) and not any(x in nudge for x in ('**Brain**', '**Projects**')),
            'nudgeTarget': nudge_target,
        })
        if not has_tool_result and self.server.lesson_calls == 0:
            tool_name = next((n for n in tool_names if n and n.endswith('load_feature_lesson')), None)
            if not tool_name:
                self._response('I can show you a lesson.', 'stop')
                return
            self.server.lesson_calls += 1
            self._response('', 'tool_calls', tool_name=tool_name)
        else:
            self._response('The onboarding coach has marked Brain as taught. Projects is next in the curriculum.', 'stop')

    def _response(self, text, finish, tool_name=None):
        choice = {'index': 0, 'message': {'role': 'assistant', 'content': text or None}, 'finish_reason': finish}
        if tool_name:
            choice['message']['tool_calls'] = [{
                'id': 'call_onboarding_lesson_fixture', 'type': 'function',
                'function': {'name': tool_name, 'arguments': json.dumps({'feature_id': BRAIN})},
            }]
        self.send_json(200, {
            'id': f'chatcmpl-onboarding-{len(self.server.requests)}',
            'object': 'chat.completion', 'created': int(time.time()), 'model': MODEL_ALIAS,
            'choices': [choice], 'usage': {'prompt_tokens': 100, 'completion_tokens': 20, 'total_tokens': 120},
        })


def main():
    if not DAEMON.is_file() or sha(DAEMON) != EXPECTED_DAEMON_SHA256:
        raise SystemExit('refusing: immutable candidate daemon is unavailable or has a different SHA-256')
    root = Path(tempfile.mkdtemp(prefix='permagent-onboarding-', dir='/private/tmp'))
    profile = root / 'profile'
    profile.mkdir(mode=0o700)
    profile.chmod(0o700)
    (profile / 'config.yaml').write_text('strix_enabled: false\n')
    daemon_port, provider_port = free_port(), free_port()
    while provider_port == daemon_port:
        provider_port = free_port()
    provider = ThreadingHTTPServer(('127.0.0.1', provider_port), DeterministicProvider)
    provider.requests, provider.lesson_calls = [], 0
    threading.Thread(target=provider.serve_forever, daemon=True).start()
    base = f'http://127.0.0.1:{daemon_port}'
    policy = root / 'loopback.sb'
    policy.write_text(f'''(version 1)
(deny default)
(allow file-read*)
(deny file-read* (subpath "/Users/j"))
(allow file-write* (subpath "{root}"))
(allow file-write* (literal "/dev/null"))
(allow process-fork)
(allow process-exec*)
(allow signal)
(allow sysctl-read)
(allow mach-lookup)
(deny mach-lookup (global-name "com.apple.securityd"))
(deny mach-lookup (global-name "com.apple.securityd.xpc"))
(allow network-bind (local ip "localhost:{daemon_port}"))
(allow network-inbound (local ip "localhost:{daemon_port}"))
(allow network-outbound (remote ip "localhost:{daemon_port}") (remote ip "localhost:{provider_port}"))
''')
    env = {key: value for key, value in os.environ.items()
           if not any(secret in key.upper() for secret in ('API_KEY', 'TOKEN', 'SECRET', 'CREDENTIAL', 'PASSWORD'))
           and not key.upper().startswith(('GOOSE_', 'PERMAGENT_', 'OPENAI_', 'ANTHROPIC_', 'AZURE_', 'GEMINI_', 'OLLAMA_'))}
    env.update({
        'PATH': '/usr/bin:/bin:/usr/sbin:/sbin', 'HOME': str(profile),
        'PERMAGENT_PATH_ROOT': str(profile), 'PERMAGENT_DISABLE_KEYRING': '1',
        'TMPDIR': str(root), 'GOOSE_TELEMETRY_ENABLED': 'false',
        'HTTP_PROXY': 'http://127.0.0.1:9', 'HTTPS_PROXY': 'http://127.0.0.1:9',
        'ALL_PROXY': 'http://127.0.0.1:9', 'NO_PROXY': 'localhost,127.0.0.1,::1',
    })
    process = None
    completed = False
    try:
        process = subprocess.Popen(
            ['/usr/bin/sandbox-exec', '-f', str(policy), str(LAUNCHER), 'agent',
             '--host', '127.0.0.1', '--port', str(daemon_port)],
            cwd=root, env=env, stdout=(root / 'daemon.log').open('wb'),
            stderr=subprocess.STDOUT, start_new_session=True)
        deadline = time.monotonic() + 50
        token_path = profile / 'secrets' / 'daemon_token.json'
        token = None
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError('candidate daemon exited before becoming ready')
            if token_path.is_file():
                token = json.loads(token_path.read_text()).get('token')
                status, _ = api(base, '/status', token, timeout=2)
                if status == 200:
                    break
            time.sleep(0.25)
        if not token:
            raise RuntimeError('candidate daemon did not create its isolated auth token')
        status, initial = api(base, '/api/onboarding/status', token)
        if status != 200 or not initial or initial['learn_next'][0]['id'] != BRAIN:
            raise RuntimeError('initial Learn Next did not expose the first unused lesson')

        provider_config = {
            'engine': 'openai_compatible', 'display_name': 'Onboarding local fixture',
            'api_url': f'http://127.0.0.1:{provider_port}/v1/chat/completions',
            'api_key': '', 'models': [MODEL_ALIAS], 'supports_streaming': False, 'requires_auth': False,
        }
        status, created = api(base, '/config/custom-providers', token, 'POST', provider_config)
        if status != 200 or not isinstance(created, dict) or not created.get('provider_name'):
            raise RuntimeError(f'could not configure isolated deterministic provider (HTTP {status})')
        provider_id = created['provider_name']
        provider_file = profile / 'custom_providers' / f'{provider_id}.json'
        stored = json.loads(provider_file.read_text())
        stored['cost_tier'] = 'local_free'
        provider_file.write_text(json.dumps(stored, indent=2) + '\n')
        provider_file.chmod(0o600)
        status, _ = api(base, f'/config/custom-providers/{urllib.parse.quote(provider_id)}', token, 'PUT', provider_config)
        if status != 200:
            raise RuntimeError(f'could not refresh local provider (HTTP {status})')
        status, _ = api(base, '/config/model-route', token, 'POST',
                        {'role': 'chat', 'provider': provider_id, 'model': MODEL_ALIAS})
        if status != 200:
            raise RuntimeError(f'could not select local Chat route (HTTP {status})')

        status, session = api(base, '/api/sessions', token, 'POST', {'workingDir': str(root)})
        if status != 200 or not session.get('id'):
            raise RuntimeError(f'could not create ordinary chat session (HTTP {status})')
        session_id = session['id']
        status, route = api(base, f'/config/chat-route/{urllib.parse.quote(session_id)}', token)
        if status != 200 or route.get('provider') != provider_id or route.get('model') != MODEL_ALIAS:
            raise RuntimeError('ordinary chat session did not resolve the selected local provider')
        req_id = str(uuid.uuid4())
        msg = {'role': 'user', 'created': int(time.time()),
               'content': [{'type': 'text', 'text': NEXT_PROMPT}],
               'metadata': {'userVisible': True, 'agentVisible': True}}
        status, accepted = api(base, f'/sessions/{urllib.parse.quote(session_id)}/reply', token, 'POST',
                              {'request_id': req_id, 'user_message': msg, 'origin': 'composed',
                               'expected_chat_route': {'provider': provider_id, 'model': MODEL_ALIAS}})
        if status != 200 or accepted.get('request_id') != req_id:
            raise RuntimeError(f'ordinary composed Chat lesson request was not accepted (HTTP {status})')
        events = read_events(base, session_id, token)
        if events[-1].get('type') != 'Finish':
            raise RuntimeError('lesson chat did not finish normally')
        status, lesson_session = api(base, f'/api/sessions/{urllib.parse.quote(session_id)}', token)
        if status != 200:
            raise RuntimeError('could not read back ordinary Chat lesson session')
        conversation = lesson_session.get('conversation') or []
        conversation_text = json.dumps(conversation, ensure_ascii=False)
        if 'Brain' not in conversation_text or 'load_feature_lesson' not in conversation_text:
            raise RuntimeError('ordinary chat transcript did not contain the real Brain lesson tool exchange')
        status, after_teach = api(base, '/api/onboarding/status', token)
        used_brain = next((item for item in after_teach.get('used', []) if item.get('id') == BRAIN), None)
        if not used_brain or not used_brain.get('taught') or any(item['id'] == BRAIN for item in after_teach['learn_next']):
            raise RuntimeError('accepted Brain lesson did not update the first-party onboarding status')
        status, settings = api(base, '/config', token)
        feature_usage = (settings or {}).get('config', {}).get('feature_usage', {})
        brain_setting = feature_usage.get(BRAIN) if isinstance(feature_usage, dict) else None
        if not brain_setting or not brain_setting.get('taught'):
            raise RuntimeError('settings readback did not persist the taught Brain usage record')
        status, journal = api(base, '/api/activity?limit=50', token)
        kinds_before_restart = sorted({item.get('kind') for item in (journal or {}).get('items', []) if item.get('kind')})

        stop_group(process)
        process = subprocess.Popen(
            ['/usr/bin/sandbox-exec', '-f', str(policy), str(LAUNCHER), 'agent',
             '--host', '127.0.0.1', '--port', str(daemon_port)],
            cwd=root, env=env, stdout=(root / 'daemon-restart.log').open('wb'),
            stderr=subprocess.STDOUT, start_new_session=True)
        deadline = time.monotonic() + 50
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError('candidate daemon exited during restart')
            try:
                status, _ = api(base, '/status', token, timeout=2)
                if status == 200:
                    break
            except urllib.error.URLError:
                pass
            time.sleep(0.25)
        status, after_restart = api(base, '/api/onboarding/status', token)
        restarted_brain = next((item for item in after_restart.get('used', []) if item.get('id') == BRAIN), None)
        if status != 200 or not restarted_brain or not restarted_brain.get('taught') or any(item['id'] == BRAIN for item in after_restart['learn_next']):
            raise RuntimeError('lesson acceptance was not hydrated after daemon restart')
        status, journal_after = api(base, '/api/activity?limit=50', token)
        kinds_after_restart = sorted({item.get('kind') for item in (journal_after or {}).get('items', []) if item.get('kind')})

        followup_id = str(uuid.uuid4())
        followup = {'role': 'user', 'created': int(time.time()),
                    'content': [{'type': 'text', 'text': FOLLOWUP_PROMPT}],
                    'metadata': {'userVisible': True, 'agentVisible': True}}
        status, accepted = api(base, f'/sessions/{urllib.parse.quote(session_id)}/reply', token, 'POST',
                               {'request_id': followup_id, 'user_message': followup, 'origin': 'typed',
                                'expected_chat_route': {'provider': provider_id, 'model': MODEL_ALIAS}})
        if status != 200 or accepted.get('request_id') != followup_id:
            raise RuntimeError(f'follow-up ordinary Chat request was not accepted (HTTP {status})')
        next_events = read_events(base, session_id, token)
        if next_events[-1].get('type') != 'Finish':
            raise RuntimeError('follow-up turn did not finish normally')
        followup_capture = provider.requests[-1]
        if followup_capture['nudgeMentionsBrain']:
            raise RuntimeError('post-restart coach offer repeated accepted Brain; '
                               f'sanitized capture={json.dumps(followup_capture, sort_keys=True)}')
        activity_route_ok = status == 200 and isinstance(journal_after, dict) and isinstance(journal_after.get('items'), list)
        if not activity_route_ok:
            raise RuntimeError('durable activity read route was unavailable after restart')

        receipt = {
            'candidateDaemonSha256': EXPECTED_DAEMON_SHA256,
            'provider': 'deterministic local OpenAI-compatible fixture; no real model invoked',
            'profile': 'fresh disposable profile; external network denied by Seatbelt; user/keychain credentials absent',
            'ordinaryUiAction': 'Learn Next Show me text sent through /sessions/{id}/reply with origin=composed',
            'initialLearnNext': initial['learn_next'][0]['id'],
            'lessonToolCalls': provider.lesson_calls,
            'ordinarySessionFinished': events[-1].get('type') == 'Finish',
            'lessonContentReadback': True,
            'settingsFeatureUsageReadback': {'brain': {'taught': bool(brain_setting and brain_setting.get('taught'))}},
            'onboardingStatusAfterLesson': {'usedBrainTaught': bool(used_brain and used_brain.get('taught')),
                                            'brainStillLearnNext': any(item['id'] == BRAIN for item in after_teach['learn_next'])},
            'onboardingStatusAfterRestart': {'usedBrainTaught': bool(restarted_brain and restarted_brain.get('taught')),
                                                'brainStillLearnNext': any(item['id'] == BRAIN for item in after_restart['learn_next'])},
            'nextOfferAfterRestart': {
                'present': followup_capture['onboardingNudgePresent'],
                'mentionsAcceptedBrain': followup_capture['nudgeMentionsBrain'],
                'offersProjects': followup_capture['nudgeMentionsProjects'],
                'target': followup_capture['nudgeTarget'],
                'note': 'Once-daily offer may have been consumed by the first turn; Projects is informational, not required.',
            },
            'activityKindsBeforeRestart': kinds_before_restart,
            'activityKindsAfterRestart': kinds_after_restart,
            'activityRouteReadAfterRestart': {'httpStatus': status, 'itemsReturned': len(journal_after['items']),
                                              'chatTurnCompletionRowsExpected': False},
            'modelRequests': len(provider.requests),
            'rawPromptsStored': False,
        }
        receipt_path = Path(__file__).resolve().with_name('onboarding-coach-local-e2e.json')
        receipt_path.write_text(json.dumps(receipt, indent=2) + '\n')
        print(json.dumps(receipt, indent=2))
        completed = True
    finally:
        stop_group(process)
        provider.shutdown()
        provider.server_close()
        if completed:
            # Leave only the small committed receipt; remove profile, test
            # database, model captures and logs from the scratch root.
            import shutil
            shutil.rmtree(root, ignore_errors=True)
        else:
            import shutil
            shutil.rmtree(root, ignore_errors=True)


if __name__ == '__main__':
    main()
