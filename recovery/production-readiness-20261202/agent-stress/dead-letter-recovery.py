#!/usr/bin/env python3
"""Exercise bounded local note recovery after a real SQLite write fault."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import runpy
import sqlite3
import tempfile
import time
import uuid

local = runpy.run_path(str(Path(__file__).with_name('forecaster-local-e2e.py')))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--launcher', required=True, type=Path)
    parser.add_argument('--daemon', required=True, type=Path)
    parser.add_argument('--output', required=True, type=Path)
    parser.add_argument('--old-control', action='store_true', help='Verify legacy count and missing recovery route.')
    args = parser.parse_args()
    receipt = {'daemonSha256': local['sha'](args.daemon), 'passed': False,
               'fixture': 'Fresh isolated profile, synthetic open note decision, one allowed original attempt. SQLite aborts the first project-note insert. Approval, recovery and worker execution use ordinary product paths.'}
    with tempfile.TemporaryDirectory(prefix='permagent-note-recovery-', dir='/private/tmp') as tmp:
        root = Path(tmp)
        profile, project = root/'profile', root/'project'
        profile.mkdir()
        project.mkdir()
        port = local['port']()
        proc, log, base, token, _ = local['start_daemon'](args.launcher, profile, root, port, 'http://127.0.0.1:9')
        def api(path, body=None, credential=None):
            return local['request'](base, path, token if credential is None else credential,
                                    'GET' if body is None else 'POST', body)
        try:
            code, project_row = api('/api/projects', {'name': 'Notes rehearsal', 'slug': 'notes-rehearsal', 'rootPath': str(project)})
            assert code == 201
            decision = str(uuid.uuid4())
            payload = {'project_id': project_row['id'], 'project_name': 'Notes rehearsal', 'title': 'Receipt note',
                       'body': 'Keep exactly one local note.', 'people': [], 'content_origin': 'synthetic rehearsal'}
            with sqlite3.connect(profile/'spectral/permagent.db', timeout=20) as db:
                db.execute("INSERT INTO decisions(id,kind,project_id,tier,headline,detail,payload_json) VALUES(?,'file_to_project',?,1,'File the note','Synthetic local note',?)",
                           (decision, project_row['id'], json.dumps(payload)))
                db.executescript("""CREATE TRIGGER qa_one_attempt AFTER INSERT ON effect_outbox BEGIN
                    UPDATE effect_outbox SET max_attempts=1 WHERE id=NEW.id;
                    END;
                    CREATE TRIGGER qa_unavailable_note BEFORE INSERT ON project_notes BEGIN
                       SELECT RAISE(ABORT, 'synthetic local notes storage temporarily unavailable');
                    END;""")
            status, answered = api(f'/api/decisions/{decision}/answer', {'answer': 'approve'})
            receipt['answerHttpStatus'] = status
            assert status == 200 and answered['decision']['answer'] == 'approve'
            with sqlite3.connect(profile/'spectral/permagent.db', timeout=20) as db:
                db.executescript('DROP TRIGGER qa_unavailable_note; DROP TRIGGER qa_one_attempt;')
                db.execute("INSERT INTO effect_outbox(id,claim_key,kind,decision_id,status,attempts,last_error) VALUES('orphan','qa:orphan','choice','deleted','dead',5,'Original decision was deleted')")
            health = api('/api/job-health')[1]
            if args.old_control:
                receipt['oldCount'] = health['dead_letters']['dead']
                receipt['noEntryDetails'] = 'entries' not in health['dead_letters']
                receipt['oldRetryHttpStatus'] = api('/api/job-health/dead-letters/orphan/retry', {'revision': '0'*64})[0]
                assert receipt['oldCount'] == 2 and receipt['noEntryDetails'] and receipt['oldRetryHttpStatus'] == 404
                receipt['passed'] = True
                return
            rows = health['dead_letters']['entries']
            entry = next(e for e in rows if e['decision_id'] == decision)
            orphan = next(e for e in rows if e['id'] == 'orphan')
            receipt['before'] = {'entry': entry, 'orphan': orphan}
            assert entry['retry_revision'] and 'temporarily unavailable' in entry['last_error'] and entry['attempts'] == 1
            assert not orphan['retry_revision'] and 'original decision' in orphan['recovery_detail'].lower()
            path = f"/api/job-health/dead-letters/{entry['id']}/retry"
            body = {'revision': entry['retry_revision']}
            receipt['unauthorizedStatus'] = api(path, body, credential='invalid-fixture-bearer')[0]
            receipt['staleStatus'] = api(path, {'revision': '0'*64})[0]
            receipt['orphanStatus'] = api('/api/job-health/dead-letters/orphan/retry', body)[0]
            with ThreadPoolExecutor(max_workers=2) as executor:
                receipt['concurrentStatuses'] = sorted(executor.map(lambda _: api(path, body)[0], range(2)))
            assert receipt['unauthorizedStatus'] == 401 and receipt['staleStatus'] == receipt['orphanStatus'] == 409
            assert receipt['concurrentStatuses'] == [202, 409]
            local['stop'](proc, log)
            proc, log, base, token, _ = local['start_daemon'](args.launcher, profile, root, port, 'http://127.0.0.1:9')
            deadline = time.monotonic() + 100
            with sqlite3.connect(profile/'spectral/permagent.db', timeout=20) as db:
                while time.monotonic() < deadline:
                    state = db.execute('SELECT status,attempts,max_attempts FROM effect_outbox WHERE id=?',(entry['id'],)).fetchone()
                    if state[0] == 'applied':
                        break
                    time.sleep(1)
                receipt['afterRestartAndDrain'] = dict(zip(('status','attempts','maxAttempts'), state))
                receipt['decision'] = db.execute('SELECT status,answer,acted_by FROM decisions WHERE id=?',(decision,)).fetchone()
                receipt['notes'] = db.execute('SELECT id,body FROM project_notes WHERE project_id=?',(project_row['id'],)).fetchall()
                receipt['audit'] = [dict(zip(('outcome','actor','principal'),r)) for r in db.execute(
                    'SELECT outcome,acted_by,principal FROM decision_audit WHERE decision_id=? ORDER BY seq',(decision,))]
            assert state == ('applied',2,2) and receipt['notes'] == [('decision-note:'+decision, payload['body'])]
            assert tuple(receipt['decision']) == ('answered','approve','jesse')
            assert any(e['outcome']=='approve' and e['principal']=='master' for e in receipt['audit'])
            assert any(e['outcome'].startswith('effect_owner_retry_requested') and 'temporarily unavailable' in e['outcome'] and e['principal']=='master' for e in receipt['audit'])
            receipt['repeatAfterApplied'] = api(path,body)[0]
            assert receipt['repeatAfterApplied'] == 409
            receipt['passed'] = True
        finally:
            local['stop'](proc,log)
            args.output.write_text(json.dumps(receipt,indent=2)+'\n')


if __name__ == '__main__':
    main()
