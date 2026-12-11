#!/usr/bin/env python3
"""Isolated synthetic WAV -> Whisper -> ordinary note -> Ollama triage -> reopen worker.

Reuses reports/record-evidence/{isolated_daemon,test_isolated_whisper_http,test_isolated_meeting_http}
and reports/world-production/run_guarded_native. Enforces macOS sandbox-exec loopback isolation
(ephemeral daemon port + Ollama 11434 only, no real ~/.permagent or Keychains). No physical capture.
"""
from __future__ import annotations

import argparse
import json
import os
import pwd
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import wave

LANE = Path(__file__).resolve().parents[3]
RECORD_DIR = LANE / 'reports/record-evidence'
sys.path.insert(0, str(RECORD_DIR))
sys.path.insert(0, str(LANE / 'reports/world-production'))

import isolated_daemon as isolated  # noqa: E402
import test_isolated_meeting_http as meeting_http  # noqa: E402
import test_isolated_whisper_http as whisper_http  # noqa: E402
from run_guarded_native import stop_owned_group  # noqa: E402

OLLAMA_HOST = 'http://127.0.0.1:11434'
CUES = ('far_open', 'far_tail')
EXCLUDED_PORTS = {3001, 3002}
_STOP = False


def _on_signal(_signum, _frame):
    global _STOP
    _STOP = True


def _sb_escape(path: Path) -> str:
    return str(path).replace('\\', '\\\\').replace('"', '\\"')


def pick_port(exclude: set[int] = frozenset()) -> int:
    forbidden = EXCLUDED_PORTS | set(exclude)
    for _ in range(64):
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            s.bind(('127.0.0.1', 0))
            port = s.getsockname()[1]
        if port not in forbidden:
            return port
    raise RuntimeError('Unable to allocate an ephemeral loopback port')


def write_sandbox_profile(path: Path, port: int, *, allow_metal: bool = False) -> Path:
    home = Path(pwd.getpwuid(os.getuid()).pw_dir).resolve()
    profile = (
        '(version 1)\n(deny default)\n(allow file-read*)\n'
        f'(deny file-read* (subpath "{_sb_escape(home / ".permagent")}") (subpath "{_sb_escape(home / "Library/Keychains")}"))\n'
        f'(allow file-write* (subpath "{_sb_escape(path.parent)}") (literal "/dev/null"))\n'
        '(allow process-fork)\n(allow process-exec*)\n(allow signal)\n(allow sysctl-read)\n(allow mach-lookup)\n'
        '(deny mach-lookup (global-name "com.apple.securityd") (global-name "com.apple.securityd.xpc"))\n'
        f'(allow network-bind (local ip "localhost:{port}"))\n'
        f'(allow network-inbound (local ip "localhost:{port}"))\n'
        f'(allow network-outbound (remote ip "localhost:11434") (remote ip "localhost:{port}"))\n'
    )
    if allow_metal:
        profile += '(allow iokit-open)\n'
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, 'w') as f:
        f.write(profile)
    return path


def resolve_artifacts(args) -> dict:
    daemon = isolated.artifact(Path(args.daemon).expanduser().resolve())
    if not os.access(daemon['path'], os.X_OK):
        raise RuntimeError(f"Daemon binary is not executable: {daemon['path']}")
    dylibs_dir = Path(args.dylibs).expanduser().resolve()
    libs = [dylibs_dir / 'libsherpa-onnx-c-api.dylib', *sorted(dylibs_dir.glob('libonnxruntime*.dylib'))]
    if len(libs) < 2 or not all(p.is_file() for p in libs):
        raise RuntimeError(f'Missing sherpa/onnxruntime dylibs in {dylibs_dir}')
    resolved_libs = sorted({p.resolve() for p in libs})
    if any(not p.is_relative_to(dylibs_dir) for p in resolved_libs):
        raise RuntimeError('Dylib symlink escapes dylibs directory')
    whisper_path = Path(args.whisper).expanduser().resolve()
    if whisper_path.name != isolated.WHISPER_NAME:
        raise RuntimeError(f'Expected bundled Whisper {isolated.WHISPER_NAME}, got {whisper_path.name}')
    whisper = isolated.artifact(whisper_path, isolated.WHISPER_SHA)
    return {'binary': daemon, 'whisper': whisper, 'dylibsDir': str(dylibs_dir),
            'libraries': [isolated.artifact(p) for p in resolved_libs]}


def bind_isolated_adapter(root: Path, port: int, artifacts: dict, ollama_model: str) -> None:
    isolated.ROOT = root
    isolated.PORT = port
    isolated.URL = f'http://127.0.0.1:{port}'
    isolated.DEBUG = Path(artifacts['dylibsDir'])
    isolated.MODEL = ollama_model

    def verify_run_manifest():
        for entry in [artifacts['binary'], artifacts['whisper'], *artifacts['libraries']]:
            isolated.artifact(entry['path'], entry['sha256'])
        return {'schema': 1, 'root': str(root), 'url': isolated.URL, **artifacts}

    isolated.manifest = verify_run_manifest


def prepare_root(root: Path, ollama_model: str) -> None:
    if root == Path.home() or '.permagent' in root.parts or Path('/Applications') in root.parents:
        raise RuntimeError('Refusing non-disposable root')
    os.chmod(root, 0o700)
    isolated.write_json(root / 'config.yaml', isolated.config())
    isolated.write_json(root / 'automation/disabled_starters.json', isolated.STARTERS)
    isolated.write_json(root / 'librarian_schedule.json', {
        'enabled': False, 'start_time': '02:00', 'duration_minutes': 240,
        'model': ollama_model, 'run_if_launched_in_window': False, 'pruning_enabled': False})
    (root / 'brain').mkdir(mode=0o700, exist_ok=True)
    fd = os.open(root / 'brain/ontology.toml', os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, 'wb') as f:
        f.write(isolated.EMPTY_ONTOLOGY)
        f.flush()
        os.fsync(f.fileno())


def start_daemon(root: Path, port: int, artifacts: dict, label: str, ready_timeout: int = 120, *, allow_metal: bool = False):
    env = isolated.child_env()
    for name in ('home', 'tmp'):
        (root / name).mkdir(mode=0o700, exist_ok=True)
    env.update(HOME=str(root / 'home'), TMPDIR=str(root / 'tmp'), GOOSE_TELEMETRY_ENABLED='false')
    env['OLLAMA_HOST'] = OLLAMA_HOST
    env['PERMAGENT_OLLAMA_HOST'] = OLLAMA_HOST
    sb_path = write_sandbox_profile(root / f'sandbox-{label}.sb', port, allow_metal=allow_metal)
    log_path = root / 'logs' / f'daemon-{label}.log'
    log_path.parent.mkdir(mode=0o700, exist_ok=True)
    # Set DYLD_LIBRARY_PATH inside /bin/sh after sandbox-exec (SIP strips DYLD_* on /usr/bin/*).
    cmd = ['/usr/bin/sandbox-exec', '-f', str(sb_path), '/bin/sh', '-c',
           'export DYLD_LIBRARY_PATH="$1"; shift; exec "$@"', '_',
           artifacts['dylibsDir'], artifacts['binary']['path'], 'agent', '--host', '127.0.0.1', '--port', str(port)]
    log_handle = log_path.open('xb')
    os.chmod(log_path, 0o600)
    proc = subprocess.Popen(cmd, cwd=root, env=env, stdout=log_handle, stderr=subprocess.STDOUT, start_new_session=True)
    deadline = time.monotonic() + ready_timeout
    try:
        while time.monotonic() < deadline:
            if _STOP:
                raise RuntimeError(f'Signal received during {label} startup')
            if proc.poll() is not None:
                raise RuntimeError(f'Daemon ({label}) exited early with code {proc.returncode}')
            try:
                isolated.request(f'http://127.0.0.1:{port}/api/projects', token=isolated.token())
                return proc, log_handle, {'label': label, 'port': port, 'url': f'http://127.0.0.1:{port}',
                                          'pid': proc.pid, 'sandboxProfile': str(sb_path), 'envKeys': sorted(env)}
            except (OSError, ValueError, KeyError, RuntimeError):
                time.sleep(0.5)
        raise RuntimeError(f'Daemon ({label}) readiness deadline exceeded')
    except Exception:
        stop_owned_group(proc)
        log_handle.close()
        raise


def verified_observations(args, artifacts: dict, evidence: dict) -> dict:
    """Bind prior native readings to an independently supplied receipt digest and both fixture WAVs."""
    path = Path(args.observed_receipt).resolve()
    receipt_artifact = isolated.artifact(path, args.observed_sha256)
    prior = json.loads(path.read_text())
    provenance = prior['provenance']
    if provenance['whisper']['sha256'] != artifacts['whisper']['sha256']:
        raise ValueError('Observed receipt names different Whisper weights')
    manifest = RECORD_DIR / 'manifest.json'
    isolated.artifact(manifest, provenance['recordManifest']['sha256'])
    rows = prior['whisperResults']
    if [row['cue'] for row in rows] != list(CUES):
        raise ValueError('Expected both source Whisper observations in order')
    evidence['observationsFrom'] = {
        'receiptSha256': receipt_artifact['sha256'], 'daemonSha256': provenance['binary']['sha256'],
        'ggufSha256': provenance['whisper']['sha256'], 'manifestSha256': isolated.digest(manifest),
    }
    return {row['cue']: row for row in rows}


def transcribe_cues(root: Path, evidence: dict, prior: dict | None = None) -> dict[str, str]:
    manifest_path = (RECORD_DIR / 'manifest.json').resolve()
    evidence['provenance']['recordManifest'] = isolated.artifact(manifest_path)
    cues = {c['id']: c for c in json.loads(manifest_path.read_text())['cues']}
    assets_root = (RECORD_DIR / 'assets').resolve()
    wav_dir = root / 'resampled-16k'
    wav_dir.mkdir(mode=0o700, exist_ok=True)
    observed = {}
    for cue_id in CUES:
        cue = cues[cue_id]
        src = (RECORD_DIR / cue['url']).resolve()
        if not src.is_relative_to(assets_root):
            raise RuntimeError(f'Fixture escapes assets: {cue_id}')
        isolated.artifact(src, cue['sha256'])
        dst = wav_dir / f'{cue_id}.wav'
        subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-i', str(src), '-ac', '1', '-ar', '16000',
                        '-c:a', 'pcm_s16le', str(dst)], check=True, timeout=30, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        with wave.open(str(dst), 'rb') as w:
            if (w.getnchannels(), w.getframerate(), w.getsampwidth()) != (1, 16000, 2):
                raise RuntimeError(f'Resampled WAV format mismatch: {cue_id}')
            duration = w.getnframes() / w.getframerate()
        started = time.monotonic()
        if prior is None:
            text = (whisper_http.upload(dst).get('text') or '').strip()
        else:
            previous = prior[cue_id]
            if (previous['passed'] is not True or previous['sourceSha256'] != cue['sha256']
                    or previous['uploadedSha256'] != isolated.digest(dst)
                    or previous['checks'] != whisper_http.evaluate(cue_id, previous['observed'])
                    or not all(previous['checks'].values())):
                raise ValueError(f'Native observation or clip hash mismatch for {cue_id}')
            text = previous['observed']
        checks = whisper_http.evaluate(cue_id, text)
        row = {'cue': cue_id, 'sourceSha256': cue['sha256'], 'uploadedSha256': isolated.digest(dst),
               'durationSeconds': duration, 'elapsedSeconds': round(time.monotonic() - started, 3),
               'observed': text, 'checks': checks, 'passed': bool(text) and all(checks.values())}
        row['source'] = 'pinned prior native upload' if prior is not None else 'current native upload'
        evidence['whisperResults'].append(row)
        meeting_http.check(evidence, f'whisper:{cue_id} observed cues', row['passed'], checks)
        observed[cue_id] = text
    return observed


def verify_reopen(evidence: dict, ollama_model: str, obs_open: str, obs_tail: str) -> None:
    isolated.manifest()
    cfg = meeting_http.api('/config')['config']
    if 'provisionedWhisper' in evidence['provenance']:
        isolated.artifact(isolated.ROOT / 'models' / isolated.WHISPER_NAME, isolated.WHISPER_SHA)
        meeting_http.check(evidence, 'reopen: provisioned Whisper base is selected',
                           cfg.get('LOCAL_WHISPER_MODEL') == 'base')
    meeting_http.check(evidence, 'reopen: local-only Ollama configuration preserved',
                       cfg.get('meeting_writeup_local_only') is True
                       and cfg.get('PERMAGENT_PACK_LOCAL_PROVIDER') == 'ollama'
                       and cfg.get('PERMAGENT_PACK_LOCAL_MODEL') == ollama_model)
    recording_id = evidence['recordingId']
    evidence['reopenProjects'] = []
    for row in evidence['projects']:
        pid, base = row['project']['id'], row['base']
        label = f"reopen:{row['project']['name']}"
        notes = meeting_http.api(base + '/notes')
        cards = meeting_http.api(base + '/cards')
        receipt = meeting_http.api(base + '/recordings/' + recording_id + '/triage')
        commitments = meeting_http.commitment_checks(cards)
        prev_card_ids = {c['id'] for c in row['cards']}
        card_links = [{'id': c['id'], 'title': c['title'], 'noteId': c['metadataJson'].get('source_note_id'),
                       'recordingId': c['metadataJson'].get('source_recording_id')} for c in cards]
        meeting_http.check(evidence, f'{label}: board card text and source links survived reopen',
                           bool(card_links) and {c['id']: c['title'] for c in row['cards']}
                           == {c['id']: c['title'] for c in card_links}
                           and all(c['recordingId'] == recording_id and c['noteId'] == row['savedNoteId']
                                   for c in card_links))
        meeting_http.check(evidence, f'{label}: note & observed transcript persisted',
                           len(notes) == 1 and notes[0]['id'] == row['savedNoteId']
                           and obs_open in notes[0]['body'] and obs_tail in notes[0]['body'])
        meeting_http.check(evidence, f'{label}: linked cards persisted with positive/cancel controls',
                           {c['id'] for c in cards} == prev_card_ids and commitments['exactlyTwo']
                           and commitments['noCancelledOrExternalTask']
                           and set(receipt['cardIds']) == prev_card_ids and receipt['status'] == 'completed')
        replay = meeting_http.api(base + '/notes', {'title': row['savedNotes'][0]['title'],
                                  'body': evidence['fixtureBody'], 'kind': 'meeting', 'recordingId': recording_id})
        cards_after = meeting_http.api(base + '/cards')
        meeting_http.check(evidence, f'{label}: post-reopen replay deduplicates & preserves cards',
                           replay['id'] == row['savedNoteId'] and replay['triage']['id'] == row['receipt']['id']
                           and replay['triage']['created'] is False and {c['id'] for c in cards_after} == prev_card_ids)
        proof = meeting_http.owned_db_evidence(pid, recording_id, receipt, tail=obs_tail)
        meeting_http.check(evidence, f'{label}: SQLite provenance intact after reopen',
                           len(proof['triageRows']) == 1 and proof['triageRows'][0]['writeup_model'] == ollama_model
                           and proof['transcriptTailInSession'] and not proof['toolContentPresent'])
        evidence['reopenProjects'].append({'projectId': pid, 'cardIds': sorted(prev_card_ids), 'cards': card_links, 'databaseProof': proof})


def run(args, evidence: dict) -> None:
    artifacts = resolve_artifacts(args)
    prior = verified_observations(args, artifacts, evidence) if args.observed_receipt else None
    if not args.transcribe_only:
        tags = isolated.request(OLLAMA_HOST + '/api/tags')
        if args.ollama_model not in {m.get('name') for m in tags.get('models', [])}:
            raise RuntimeError(f'Local Ollama model {args.ollama_model!r} is not installed at {OLLAMA_HOST}')
    root = Path(tempfile.mkdtemp(prefix='permagent-meeting-reopen-', dir='/private/tmp')).resolve()
    evidence['provenance'].update({**artifacts, 'ollamaHost': None if args.transcribe_only else OLLAMA_HOST,
                                   'ollamaModel': None if args.transcribe_only else args.ollama_model,
                                   'disposableRoot': str(root), 'cleanedUp': False})
    proc = log_handle = None
    try:
        port1 = pick_port()
        bind_isolated_adapter(root, port1, artifacts, args.ollama_model)
        prepare_root(root, args.ollama_model)
        proc, log_handle, boot1 = start_daemon(root, port1, artifacts, 'boot1', allow_metal=args.allow_metal)
        evidence['provenance']['boot1'] = boot1
        if prior is None:
            evidence['provenance']['provisionedWhisper'] = isolated.provision(artifacts)
        obs = transcribe_cues(root, evidence, prior)
        if args.transcribe_only:
            stop_owned_group(proc)
            log_handle.close()
            boot1['exitCode'] = proc.returncode
            proc = log_handle = None
            return
        obs_open, obs_tail = obs['far_open'], obs['far_tail']
        meeting_http.SCENARIOS['whisper-observed'] = {
            'transcript': f'**Others:** {obs_open}\n\n**Others:** {obs_tail}',
            'tail': obs_tail, 'negations': [obs_open],
        }
        meeting_http.execute(evidence, args.timeout, 'whisper-observed', single_recording=not args.same_id_two_projects)
        stop_owned_group(proc); log_handle.close(); boot1['exitCode'] = proc.returncode; proc = log_handle = None

        port2 = pick_port(exclude={port1})
        bind_isolated_adapter(root, port2, artifacts, args.ollama_model)
        proc, log_handle, boot2 = start_daemon(root, port2, artifacts, 'boot2', allow_metal=args.allow_metal)
        evidence['provenance']['boot2'] = boot2
        verify_reopen(evidence, args.ollama_model, obs_open, obs_tail)
        stop_owned_group(proc); log_handle.close(); boot2['exitCode'] = proc.returncode; proc = log_handle = None
    finally:
        if proc is not None:
            stop_owned_group(proc)
        if log_handle is not None:
            log_handle.close()
        if not args.keep_root:
            shutil.rmtree(root, ignore_errors=True)
            evidence['provenance']['cleanedUp'] = not root.exists()


def main() -> None:
    signal.signal(signal.SIGTERM, _on_signal)
    signal.signal(signal.SIGINT, _on_signal)
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--daemon', required=True)
    p.add_argument('--dylibs', required=True)
    p.add_argument('--whisper', required=True)
    p.add_argument('--receipt', required=True)
    p.add_argument('--ollama-model', default='qwen2.5:7b')
    p.add_argument('--timeout', type=int, default=900, help='Seconds to allow for cold model load and write-up.')
    p.add_argument('--same-id-two-projects', action='store_true', help='Historical cross-project identity collision control.')
    p.add_argument('--observed-receipt', help='Reuse exact native Whisper observations instead of uploading the cues again.')
    p.add_argument('--observed-sha256', help='Independently recorded SHA-256 of the original native receipt.')
    p.add_argument('--allow-metal', action='store_true', help='Allow IOKit device opens in the isolated daemon sandbox for the Metal control.')
    p.add_argument('--transcribe-only', action='store_true', help='Check both Whisper uploads and stop before Ollama triage or restart.')
    p.add_argument('--keep-root', action='store_true')
    args = p.parse_args()
    if bool(args.observed_receipt) != bool(args.observed_sha256):
        p.error('--observed-receipt and --observed-sha256 must be supplied together')
    if args.transcribe_only and args.observed_receipt:
        p.error('--transcribe-only requires fresh native uploads')
    receipt = Path(args.receipt).expanduser().resolve()
    method = 'Synthetic 16 kHz WAV uploads to the isolated Whisper endpoint'
    if args.observed_receipt:
        method = 'Pinned prior native Whisper observations of both checked synthetic WAVs'
    if not args.transcribe_only:
        method += ', followed by meeting triage and daemon restart'
    evidence = {'method': method, 'captureSource': 'synthetic',
                'mode': 'transcribe-only' if args.transcribe_only else 'triage-and-reopen',
                'allowMetal': args.allow_metal, 'sameIdTwoProjects': args.same_id_two_projects,
                'startedUtc': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()), 'tokenLogged': False,
                'provenance': {}, 'whisperResults': [], 'checks': []}
    try:
        run(args, evidence)
    except Exception as error:
        evidence['error'] = meeting_http.failure_details(error)
    finally:
        evidence['finishedUtc'] = time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())
        evidence['passed'] = 'error' not in evidence and bool(evidence['checks']) and all(c['passed'] for c in evidence['checks'])
        isolated.write_json(receipt, evidence)
    print(json.dumps({'passed': evidence['passed'], 'receipt': str(receipt),
                      'checks': len(evidence['checks']), 'failed': [c['name'] for c in evidence['checks'] if not c['passed']]}))
    raise SystemExit(0 if evidence['passed'] else 1)


if __name__ == '__main__':
    main()
