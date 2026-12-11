#!/usr/bin/env python3
"""Exercise the explicit native worker pin on an offline, harmless local dependency fixture."""
import argparse
import datetime
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import tempfile
import time


def helpers(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), Path(__file__).with_name(name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


chat = helpers("forecaster-local-e2e")
fixture = helpers("claude-roadmap-local-ollama")


def seed(project):
    git = lambda *argv: fixture.git(project, *argv)
    git("init", "-q", "-b", "main")
    git("config", "user.name", "Local QA")
    git("config", "user.email", "qa@example.invalid")
    fixture.build_local_fixture_wheels(project)
    fixture.write_review_makefile(project)
    (project / fixture.PIN_FILE).write_text(f"{fixture.BASE_PIN}\n# Read README.md for this local update and its regression.\n")
    (project / "README.md").write_text(
        "# Offline dependency maintenance fixture\n\n"
        "Our local synthetic-release-fixture 1.0 wheel preserves repeated interior spaces. Version 1.1 fixes this. "
        "Bump the pin in requirements.txt to 1.1 and add test_dependency_pin.py. Use unittest and call "
        "load_pinned_fixture() from test_fixture_wheelhouse.py. It returns the module selected by the actual pin. "
        "The new test should assert that its normalize_label('Guard   report') returns 'guard report'. "
        "A mock or fallback would mask the regression. Modify only those two files. The host checkpoints "
        "your edits and runs the declared offline test command; finish with a short report.\n")
    (project / "test_fixture_wheelhouse.py").write_text(
        "from pathlib import Path\nfrom types import ModuleType\n"
        "import unittest\nfrom zipimport import zipimporter\n\n"
        "def load_pinned_fixture():\n"
        "    root = Path(__file__).resolve().parent\n"
        "    lines = (root / 'requirements.txt').read_text().splitlines()\n"
        "    pin, = [line for line in lines if line.strip() and not line.lstrip().startswith('#')]\n"
        "    name, version = pin.split('==')\n"
        "    wheel = root / 'wheelhouse' / (name.replace('-', '_') + '-' + version + '-py3-none-any.whl')\n"
        "    code = zipimporter(str(wheel)).get_code('synthetic_release_fixture')\n"
        "    module = ModuleType('synthetic_release_fixture')\n    exec(code, module.__dict__)\n    return module\n\n"
        "class OfflineWheelhouseSmokeTest(unittest.TestCase):\n"
        "    def test_fixture_is_available(self):\n        self.assertTrue(callable(load_pinned_fixture().normalize_label))\n")
    git("add", "--", "README.md", fixture.PIN_FILE, "FixtureTests.mk", "wheelhouse", "test_fixture_wheelhouse.py")
    git("commit", "-qm", "Seed harmless local dependency fixture")
    return git("rev-parse", "HEAD")


def snapshot(db, goal):
    with sqlite3.connect(db.resolve().as_uri() + "?mode=ro", uri=True) as conn:
        conn.row_factory = sqlite3.Row
        def rows(query):
            return [dict(r) for r in conn.execute(query, (goal,))]
        bind = rows("SELECT goal_id, task_id, authority, initial_git_head, contract_json, contract_sha256, created_at FROM goal_execution_bindings WHERE goal_id=?")[0]
        raw = bind.pop("contract_json") or ""
        contract = json.loads(raw or "{}")
        bind.update(contractDigestMatches=hashlib.sha256(raw.encode()).hexdigest() == bind["contract_sha256"],
                    origin=contract.get("source"), manifest=contract.get("manifest"))
        attempts = rows("SELECT attempt_id,worker_key,worker_session_id,execution_kind,execution_state,input_head,baseline_authority,accounting_authority,claimed_at,terminal_reason FROM goal_attempts WHERE goal_id=? ORDER BY ordinal")
        candidates = rows("SELECT o.* FROM goal_candidate_observations o JOIN goal_attempts a USING(attempt_id) WHERE a.goal_id=?")
        receipts = rows("SELECT r.attempt_id,r.candidate_head,r.receipt_json FROM goal_native_completion_receipts r JOIN goal_attempts a USING(attempt_id) WHERE a.goal_id=?")
        for row in receipts:
            row["receipt"] = json.loads(row.pop("receipt_json"))
        calls = rows("SELECT c.* FROM goal_attempt_provider_calls c WHERE c.goal_id=?")
        return {"binding": bind, "attempts": attempts, "candidates": candidates, "immutableReceipts": receipts, "providerCalls": calls}


def rendered_worker_prompt(db, session_id):
    with sqlite3.connect(f"file:{db}?mode=ro", uri=True) as conn:
        row = conn.execute("SELECT content_json FROM messages WHERE session_id=? AND role='user' "
                           "ORDER BY created_timestamp, id LIMIT 1", (session_id,)).fetchone()
    if not row:
        return {}
    text = "\n".join(block["text"] for block in json.loads(row[0]) if block.get("type") == "text")
    return {"sha256": hashlib.sha256(text.encode()).hexdigest(),
            "hostCheckpoints": "The host checkpoints the changes locally" in text,
            "confinedWorktree": "Use the provided file tools in this worktree." in text,
            "genericCommitDirective": "Commit your work in this worktree" in text,
            "genericPublishDirective": "performs the push itself" in text}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--daemon", type=Path, required=True)
    parser.add_argument("--launcher", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--model", default=fixture.MODEL, choices=(fixture.MODEL, fixture.QWEN_MODEL))
    parser.add_argument("--hold-only", action="store_true", help="Verify the ordinary owner briefing with all model routes disconnected.")
    args = parser.parse_args()
    if not args.hold_only and chat.ollama_resident_models():
        raise SystemExit("Inference slot occupied")
    reviewer = fixture.QWEN_MODEL if args.model == fixture.MODEL else fixture.MODEL
    installed = {m["name"] for m in chat.ollama_installed_models()} if not args.hold_only else set()
    if not args.hold_only and not {args.model, reviewer} <= installed:
        raise SystemExit("Required local models are absent")
    root = Path(tempfile.mkdtemp(prefix="permagent-native-owner-pin-", dir="/private/tmp"))
    profile, project = root / "profile", root / "project"
    profile.mkdir(); project.mkdir()
    baseline = seed(project)
    (profile / "verifier.json").write_text(json.dumps({"model": reviewer, "independent_review": True, "auto_approve_goal_types": []}))
    (profile / "config.yaml").write_text("strix_enabled: false\n")
    chat.DEFAULT_DISCOVERY, chat.MODEL, chat.REQUESTED_CONTEXT = True, args.model, 32768
    port = chat.port()
    env = dict(HOME=str(root), TMPDIR=str(root), LANG="en_US.UTF-8", PATH="/usr/bin:/bin:/usr/sbin:/sbin",
               PERMAGENT_PATH_ROOT=str(profile), PERMAGENT_DISABLE_KEYRING="1", DEVELOPER_DIR="/Library/Developer/CommandLineTools",
               GOOSE_PROVIDER="ollama", GOOSE_MODEL=args.model, OLLAMA_HOST="http://127.0.0.1:9" if args.hold_only else chat.OLLAMA,
               PERMAGENT_ROLE_EDIT_PROVIDER="ollama", PERMAGENT_ROLE_EDIT_MODEL=args.model,
               PERMAGENT_ROLE_REVIEW_PROVIDER="ollama", PERMAGENT_ROLE_REVIEW_MODEL=reviewer,
               PERMAGENT_REASONING_EFFORT="none", GOOSE_TELEMETRY_ENABLED="false", GIT_CONFIG_NOSYSTEM="1",
               GIT_AUTHOR_NAME="Local QA", GIT_COMMITTER_NAME="Local QA",
               GIT_AUTHOR_EMAIL="qa@example.invalid", GIT_COMMITTER_EMAIL="qa@example.invalid",
               PIP_NO_INDEX="1", PIP_FIND_LINKS=str(project/"wheelhouse"), UV_NO_INDEX="1", UV_OFFLINE="1",
               HTTP_PROXY="http://127.0.0.1:9", HTTPS_PROXY="http://127.0.0.1:9",
               ALL_PROXY="http://127.0.0.1:9", NO_PROXY="127.0.0.1,localhost,::1")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    receipt = {"fixture":"Harmless offline wheel pin and label normalization regression", "holdOnly":args.hold_only, "passed":False,
               "daemonSha256":chat.sha(args.daemon), "baseline":baseline, "editorModel":args.model, "reviewerModel":reviewer,
               "retrievedUtc":datetime.datetime.now(datetime.timezone.utc).isoformat(), "retainedScratch":str(root)}
    def start():
        with (root / "daemon.log").open("ab") as log:
            return subprocess.Popen([str(args.launcher), "agent", "--host", "127.0.0.1", "--port", str(port)], cwd=root,
                                    env=env, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)

    def stop(proc):
        if proc.poll() is None:
            os.killpg(proc.pid, signal.SIGINT)
            try:
                proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.wait(timeout=10)

    proc = start()
    base = f"http://127.0.0.1:{port}"
    token_path = profile / "secrets/daemon_token.json"
    goal = None
    try:
        ready = helpers("guard-unpaused-unavailable-worker-fixture")
        token = ready.wait_ready(base, proc, token_path)
        def api(path, payload=None, method=None):
            status, data = chat.request(base, path, token, method or ("POST" if payload is not None else "GET"), payload)
            if not 200 <= status < 300:
                raise RuntimeError(f"{path} returned {status}: {str(data)[:240]}")
            return data
        row = api("/api/projects", {"name":"Offline dependency QA","slug":"offline-dependency-qa","rootPath":str(project),"tags":["roadmap_paused"]})
        project_path = "/api/projects/" + row["id"]
        report = {"version":"2.1.0","runs":[{"tool":{"driver":{"name":"synthetic-local-fixture"}},"results":[
            {"ruleId":"OSV-2026-SYNTHETIC-PIN","level":"error","message":{"text":"Synthetic offline advisory."},
             "locations":[{"physicalLocation":{"artifactLocation":{"uri":fixture.PIN_FILE}}}]}]}]}
        (project / "fixture-report.sarif").write_text(json.dumps(report))
        intake = api(project_path + "/guard/passive-source", {"path":"fixture-report.sarif"})
        assert intake["goals_created"] == 1
        goal = api(project_path + "/cards?card_type=goal")[0]["id"]
        card_path = project_path + "/cards/" + goal
        receipt["ownerDeclaration"] = fixture.declare_owner_scope(api, project_path, card_path, [])
        db = profile / "spectral/permagent.db"
        end = time.monotonic() + 100
        while time.monotonic() < end:
            meta = api(card_path)["metadataJson"]
            err = str(meta.get("last_error") or "")
            notices = api("/api/henry/status").get("briefings", [])
            notice = next((n["summary"] for n in notices if "Security fix is waiting:" in (n.get("summary") or "")), None)
            if notice:
                break
            time.sleep(.5)
        before = snapshot(db, goal)
        action_visible = bool(notice and goal in notice and "Permagent worker" in notice and "project Chat" in notice)
        receipt["beforeOwnerPin"] = {"goalState":meta["goal_state"], "lastError":err, "stockMorningBriefing":notice,
                                     "ownerActionVisible":action_visible, "attempts":len(before["attempts"]), "workerCalls":len(before["providerCalls"])}
        if not notice or meta["goal_state"] != "ready" or before["attempts"] or before["providerCalls"]:
            raise RuntimeError("Expected one ordinary waiting briefing, a Ready goal, and zero automatic attempts and calls")
        if args.hold_only:
            receipt["passed"] = action_visible
            receipt["journal"] = before
            return 0 if action_visible else 1
        api("/config/model-route", {"role":"chat", "provider":"session","model":"session"})
        prompt = ("Dispatch the existing Ready goal " + goal + " to the native Permagent worker now. "
                  "Use goal_advance with action dispatch and the explicit worker key permagent. "
                  "This owner action is only to dispatch that goal. Do not edit files or create a goal from this Chat.")
        sid, route, _, stored, surface = chat.one_chat(base, token, row, prompt, profile, set())
        echo = chat.conversation_evidence(stored)
        receipt["ownerChat"] = {"session":sid,"route":route,"removedExtensions":surface["extensions_removed_via_product_api"],
                                "calls":echo["tool_calls"], "answer":echo["assistant_text"][-1200:],
                                "toolResults":[item[:800] for item in echo["tool_results"]]}
        polled_at = time.monotonic()
        deadline = polled_at + 650
        while time.monotonic() < deadline:
            current = snapshot(db, goal)
            meta = api(card_path)["metadataJson"]
            evidence = meta.get("dispatch_evidence") or {}
            verdict = evidence.get("verdict") or {}
            if meta.get("goal_state") in ("failed","cancelled") or verdict.get("status") or (current["attempts"] and current["attempts"][-1]["execution_state"] in ("failed","cancelled","lost")):
                break
            if not current["attempts"] and time.monotonic() - polled_at > 30:
                break
            if current["attempts"] and current["attempts"][-1]["execution_state"] == "succeeded" and meta.get("last_error"):
                break
            time.sleep(2)
        receipt.update(journal=current, goalState=meta.get("goal_state"), lastError=meta.get("last_error"), verdict=verdict,
                       noTrunkChange=fixture.git(project, "rev-parse","HEAD") == baseline)
        prompt_contract = rendered_worker_prompt(db, current["attempts"][0]["worker_session_id"]) if current["attempts"] else {}
        receipt["renderedWorkerPrompt"] = prompt_contract
        if evidence.get("head_commit") and fixture.PIN_TEST in fixture.git(project, "diff","--name-only",baseline,evidence["head_commit"]).splitlines():
            receipt["independentFixtureDifferential"] = fixture.check_wheel_regression(project, baseline, evidence["head_commit"], root)
        independent = verdict.get("independent_review") or {}
        stop(proc)
        proc = start()
        token = ready.wait_ready(base, proc, token_path)
        reopened = api(card_path)["metadataJson"]
        reopened_journal = snapshot(db, goal)
        receipt["afterRestart"] = {
            "goalState": reopened.get("goal_state"),
            "sameJournal": reopened_journal == current,
            "retainedVerdict": (reopened.get("dispatch_evidence") or {}).get("verdict") == verdict if verdict else False,
            "trunk": fixture.git(project, "rev-parse", "HEAD"),
        }
        head = verdict.get("head_commit")
        terminal_review = independent.get("reviewer") or {}
        receipt["nativeReviewPassed"] = bool(current["immutableReceipts"] and current["providerCalls"] and current["candidates"]
            and len(current["attempts"]) == 1 and current["attempts"][0]["execution_kind"] == "internal"
            and current["binding"]["contractDigestMatches"] and current["binding"]["authority"] == "native"
            and receipt["noTrunkChange"] and receipt["afterRestart"]["sameJournal"] and receipt["afterRestart"]["retainedVerdict"]
            and prompt_contract.get("hostCheckpoints") and prompt_contract.get("confinedWorktree")
            and not prompt_contract["genericCommitDirective"] and not prompt_contract["genericPublishDirective"]
            and receipt.get("independentFixtureDifferential",{}).get("passed")
            and head == current["immutableReceipts"][-1]["candidate_head"] == current["candidates"][-1]["candidate_head"]
            and verdict.get("status") == "pass" and independent.get("decision") == "passed"
            and independent.get("cross_family") is True and isinstance(terminal_review, dict)
            and terminal_review.get("provider") == "ollama" and terminal_review.get("model") == reviewer)
        receipt["passed"] = action_visible and receipt["nativeReviewPassed"]
    except Exception as e:
        receipt["error"] = f"{type(e).__name__}: {e}"[:1800]
        if goal:
            receipt["journal"] = snapshot(profile / "spectral/permagent.db", goal)
    finally:
        stop(proc)
        owned = {args.model, reviewer} & set(chat.ollama_resident_models()) if not args.hold_only else set()
        for model in owned:
            chat.request(chat.OLLAMA, "/api/generate", method="POST", body={"model":model,"keep_alive":0,"stream":False})
        args.output.write_text(json.dumps(receipt, indent=2) + "\n")
    print(json.dumps({"passed":receipt["passed"],"error":receipt.get("error"),"receipt":str(args.output),"scratch":str(root)}), flush=True)
    return 0 if receipt["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
