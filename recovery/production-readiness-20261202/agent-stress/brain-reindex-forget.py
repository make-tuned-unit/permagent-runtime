#!/usr/bin/env python3
"""Real-daemon multi-source Brain reindex, search, exact-key forget, restart, and intentional re-ingest test."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import time
from urllib.error import URLError
from urllib.parse import urlencode

common = runpy.run_path(str(Path(__file__).with_name("onboarding-coach-local-e2e.py")))


def run(daemon: Path, dylibs: Path, root: Path) -> dict:
    candidate_sha256 = common["sha"](daemon)
    profile = root / "profile"
    profile.mkdir()
    home = root / "home"
    home.mkdir()
    (profile / "config.yaml").write_text("strix_enabled: false\n")

    alpha_dir = root / "worktrees" / "alpha"
    (alpha_dir / "src").mkdir(parents=True)
    beta_dir = root / "worktrees" / "beta"
    beta_dir.mkdir(parents=True)

    code_sym_v1 = "amberfalconledgerone"
    doc_v1 = "obsidianquartzalpha1"
    doc_v2 = "obsidianquartzalpha2"
    doc_v3 = "obsidianquartzalpha3"
    note_v1 = "saffronkestrelnote1"
    note_v2 = "saffronkestrelnote2"
    beta_doc_tok = "cobaltanchorbeta1"
    beta_note_tok = "verdigrisharborbeta1"

    (alpha_dir / "src" / f"{code_sym_v1}.rs").write_text(
        f"pub fn {code_sym_v1}(amount: u64) -> u64 {{\n    amount + 1\n}}\n"
    )
    (alpha_dir / "README.md").write_text(
        f"Alpha worktree guide: {doc_v1} documents the initial pipeline.\n"
    )
    (beta_dir / "README.md").write_text(
        f"Beta retained handbook: {beta_doc_tok} remains untouched across Alpha edits and forgets.\n"
    )

    env = {
        "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
        "HOME": str(home),
        "TMPDIR": str(root),
        "PERMAGENT_PATH_ROOT": str(profile),
        "PERMAGENT_DISABLE_KEYRING": "1",
        "GOOSE_TELEMETRY_ENABLED": "false",
        "OLLAMA_HOST": "http://127.0.0.1:9",
        "NO_PROXY": "localhost,127.0.0.1,::1",
    }
    port = common["free_port"]()
    base = f"http://127.0.0.1:{port}"
    policy = root / "loopback.sb"
    policy.write_text(
        f"""(version 1)
(deny default)
(allow file-read*)
(deny file-read* (subpath "{Path.home() / '.permagent'}"))
(allow file-write* (subpath "{root}") (literal "/dev/null"))
(allow process-fork) (allow process-exec*) (allow signal) (allow sysctl-read)
(allow mach-lookup)
(deny mach-lookup (global-name "com.apple.securityd") (global-name "com.apple.securityd.xpc"))
(allow network-bind (local ip "localhost:{port}"))
(allow network-inbound (local ip "localhost:{port}"))
(allow network-outbound (remote ip "localhost:{port}"))
"""
    )
    command = [
        "/usr/bin/sandbox-exec",
        "-f",
        str(policy),
        "/usr/bin/env",
        "DYLD_LIBRARY_PATH=" + str(dylibs),
        str(daemon),
    ]
    process = None
    token = None
    token_file = profile / "secrets" / "daemon_token.json"

    def start() -> str:
        nonlocal process
        with (root / "daemon.log").open("ab") as log:
            process = subprocess.Popen(
                [*command, "agent", "--host", "127.0.0.1", "--port", str(port)],
                cwd=root,
                env=env,
                stdout=log,
                stderr=subprocess.STDOUT,
                start_new_session=True,
            )
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError(f"daemon exited with {process.returncode}")
            try:
                if token_file.exists() and common["api"](base, "/status", timeout=2)[0] == 200:
                    return json.loads(token_file.read_text())["token"]
            except (OSError, URLError):
                pass
            time.sleep(0.25)
        raise RuntimeError("timed out waiting for the isolated daemon")

    def req(method: str, path: str, body=None, expect: int | tuple[int, ...] = 200):
        status, payload = common["api"](base, path, token, method, body, timeout=60)
        allowed = (expect,) if isinstance(expect, int) else expect
        if status not in allowed:
            raise RuntimeError(f"{method} {path} returned HTTP {status} (expected {allowed}): {payload}")
        return status, payload

    def get_memory(key: str):
        return common["api"](base, f"/api/brain/memory?{urlencode({'key': key})}", token, "GET", timeout=30)

    def forget_memory(key: str) -> dict:
        _, payload = req("DELETE", f"/api/brain/memory?{urlencode({'key': key})}", expect=200)
        return payload

    def search_keys(query: str, **extra) -> list[str]:
        params = {"q": query, "source": "memory", **extra}
        _, payload = req("GET", f"/api/brain/search?{urlencode(params)}", expect=200)
        return [item["key"] for item in payload.get("results", []) if item.get("key")]

    def fts_keys(query: str) -> list[str]:
        _, payload = req("GET", f"/api/brain/memories?{urlencode({'q': query, 'limit': 50})}", expect=200)
        return [item["key"] for item in payload.get("memories", []) if item.get("key")]

    def wait_for_memory(key: str, needle: str, timeout: float = 15.0) -> dict:
        deadline = time.monotonic() + timeout
        last = None
        while time.monotonic() < deadline:
            status, payload = get_memory(key)
            last = (status, payload)
            if status == 200 and isinstance(payload, dict) and needle in payload.get("text", ""):
                return payload
            time.sleep(0.2)
        raise RuntimeError(f"timed out waiting for memory {key!r} containing {needle!r}; last={last}")

    def require(cond: bool, msg: str) -> None:
        if not cond:
            raise AssertionError(msg)

    try:
        token = start()

        # 1. Create two projects: Alpha (code + doc + note) and Beta (unrelated retained doc + note).
        _, alpha = req(
            "POST",
            "/api/projects",
            {"name": "Alpha Worktree", "slug": "alpha-worktree", "rootPath": str(alpha_dir)},
            expect=201,
        )
        _, beta = req(
            "POST",
            "/api/projects",
            {"name": "Beta Retained", "slug": "beta-retained", "rootPath": str(beta_dir)},
            expect=201,
        )
        alpha_id, beta_id = alpha["id"], beta["id"]

        # 2. Multi-source ingest: worktree reindex (code map + README.md) and project notes.
        _, alpha_idx = req("POST", f"/api/projects/{alpha_id}/index-code", expect=200)
        _, beta_idx = req("POST", f"/api/projects/{beta_id}/index-code", expect=200)
        _, alpha_note = req(
            "POST",
            f"/api/projects/{alpha_id}/notes",
            {"title": "Alpha Runbook", "body": f"Alpha note marker: {note_v1} for handoff."},
            expect=200,
        )
        _, beta_note = req(
            "POST",
            f"/api/projects/{beta_id}/notes",
            {"title": "Beta Anchor", "body": f"Unrelated retained note: {beta_note_tok} must survive."},
            expect=200,
        )

        alpha_code_key = f"code:{alpha_id}:map"
        alpha_doc_key = f"doc:{alpha_id}:README.md"
        alpha_note_key = alpha_note["memory_key"]
        beta_doc_key = f"doc:{beta_id}:README.md"
        beta_note_key = beta_note["memory_key"]

        require(alpha_idx.get("indexed") is True and alpha_idx.get("files", 0) >= 1, f"bad alpha index: {alpha_idx}")
        require(alpha_idx.get("memoryKey") == alpha_code_key, f"unexpected alpha code key: {alpha_idx}")
        require(beta_idx.get("indexed") is True and beta_idx.get("memoryKey") == beta_doc_key, f"bad beta index: {beta_idx}")
        require(alpha_doc_key != beta_doc_key, "same-named docs across projects must have distinct keys")
        require(alpha_note_key == f"note:{alpha_id}:{alpha_note['id']}", f"unexpected alpha note key: {alpha_note_key}")
        require(beta_note_key == f"note:{beta_id}:{beta_note['id']}", f"unexpected beta note key: {beta_note_key}")

        # Verify exact-key readback and source diversity.
        st, alpha_code_mem = get_memory(alpha_code_key)
        require(st == 200 and code_sym_v1 in alpha_code_mem["text"], f"missing alpha code map: {st} {alpha_code_mem}")
        st, alpha_doc_mem = get_memory(alpha_doc_key)
        require(st == 200 and doc_v1 in alpha_doc_mem["text"], f"missing alpha doc: {st} {alpha_doc_mem}")
        st, alpha_note_mem = get_memory(alpha_note_key)
        require(st == 200 and note_v1 in alpha_note_mem["text"], f"missing alpha note: {st} {alpha_note_mem}")
        st, beta_doc_mem = get_memory(beta_doc_key)
        require(st == 200 and beta_doc_tok in beta_doc_mem["text"], f"missing beta doc: {st} {beta_doc_mem}")
        st, beta_note_mem = get_memory(beta_note_key)
        require(st == 200 and beta_note_tok in beta_note_mem["text"], f"missing beta note: {st} {beta_note_mem}")

        # Verify search (recall + FTS + project-scoped recall).
        require(alpha_doc_key in search_keys(doc_v1), "unscoped recall missed alpha doc")
        require(alpha_note_key in search_keys(note_v1), "unscoped recall missed alpha note")
        require(beta_note_key in search_keys(beta_note_tok), "unscoped recall missed beta note")
        require(alpha_doc_key in search_keys(doc_v1, scope_cwd=str(alpha_dir)), "scoped recall missed alpha doc")
        require(beta_doc_key not in search_keys(beta_doc_tok, scope_cwd=str(alpha_dir)), "scoped recall leaked beta doc")
        require(alpha_doc_key in fts_keys(doc_v1), "FTS missed alpha doc")
        require(alpha_note_key in fts_keys(note_v1), "FTS missed alpha note")

        # 3. In-place edit + reindex: replaces stable doc key without duplicating or touching Beta.
        (alpha_dir / "README.md").write_text(
            f"Alpha worktree guide: {doc_v2} replaces the initial pipeline.\n"
        )
        req("POST", f"/api/projects/{alpha_id}/index-code", expect=200)
        st, edited_doc = get_memory(alpha_doc_key)
        require(st == 200 and doc_v2 in edited_doc["text"] and doc_v1 not in edited_doc["text"], "doc edit did not replace in place")
        require(alpha_doc_key not in fts_keys(doc_v1), "stale v1 token remained in FTS after reindex")
        require(alpha_doc_key in fts_keys(doc_v2), "v2 token missing from FTS after reindex")
        st, beta_doc_after_edit = get_memory(beta_doc_key)
        require(st == 200 and beta_doc_tok in beta_doc_after_edit["text"], "alpha reindex disturbed beta doc")

        # 4. Exact-key forget of derived memories (worktree doc + project note), leaving sources & unrelated intact.
        forget_doc = forget_memory(alpha_doc_key)
        forget_note = forget_memory(alpha_note_key)
        forget_doc_repeat = forget_memory(alpha_doc_key)
        require(forget_doc == {"existed": True, "verified": True}, f"unexpected doc forget: {forget_doc}")
        require(forget_note == {"existed": True, "verified": True}, f"unexpected note forget: {forget_note}")
        require(forget_doc_repeat == {"existed": False, "verified": True}, f"repeat forget should be no-op: {forget_doc_repeat}")

        require(get_memory(alpha_doc_key)[0] == 404, "forgotten alpha doc still readable by key")
        require(get_memory(alpha_note_key)[0] == 404, "forgotten alpha note still readable by key")
        require(alpha_doc_key not in search_keys(doc_v2), "forgotten alpha doc still in recall")
        require(alpha_note_key not in search_keys(note_v1), "forgotten alpha note still in recall")
        require(alpha_doc_key not in fts_keys(doc_v2), "forgotten alpha doc still in FTS")
        require(alpha_note_key not in fts_keys(note_v1), "forgotten alpha note still in FTS")

        # Derived-memory forget does NOT delete underlying source artifacts or unrelated memories.
        require((alpha_dir / "README.md").is_file(), "forgetting derived doc must not delete worktree file")
        _, alpha_notes_before_restart = req("GET", f"/api/projects/{alpha_id}/notes", expect=200)
        require(any(n["id"] == alpha_note["id"] for n in alpha_notes_before_restart), "forgetting derived note must not delete project note row")
        require(get_memory(alpha_code_key)[0] == 200, "unrelated alpha code map should remain")
        require(get_memory(beta_doc_key)[0] == 200, "unrelated beta doc should remain")
        require(get_memory(beta_note_key)[0] == 200, "unrelated beta note should remain")

        # 5. Restart daemon: forgotten derived memories stay gone; retained memories & source rows survive.
        common["stop_group"](process)
        restarted_token = start()
        require(restarted_token == token, "restarted daemon token changed unexpectedly")

        require(get_memory(alpha_doc_key)[0] == 404, "forgotten alpha doc resurrected after restart")
        require(get_memory(alpha_note_key)[0] == 404, "forgotten alpha note resurrected after restart")
        require(alpha_doc_key not in search_keys(doc_v2), "forgotten alpha doc in recall after restart")
        require(alpha_note_key not in search_keys(note_v1), "forgotten alpha note in recall after restart")
        require(alpha_doc_key not in fts_keys(doc_v2), "forgotten alpha doc in FTS after restart")
        require(alpha_note_key not in fts_keys(note_v1), "forgotten alpha note in FTS after restart")

        st, code_after_restart = get_memory(alpha_code_key)
        require(st == 200 and code_sym_v1 in code_after_restart["text"], "alpha code map lost across restart")
        st, beta_doc_after_restart = get_memory(beta_doc_key)
        require(st == 200 and beta_doc_tok in beta_doc_after_restart["text"], "beta doc lost across restart")
        st, beta_note_after_restart = get_memory(beta_note_key)
        require(st == 200 and beta_note_tok in beta_note_after_restart["text"], "beta note lost across restart")
        require(beta_note_key in search_keys(beta_note_tok), "beta note not searchable after restart")
        _, alpha_notes_after_restart = req("GET", f"/api/projects/{alpha_id}/notes", expect=200)
        require(any(n["id"] == alpha_note["id"] for n in alpha_notes_after_restart), "alpha note row lost across restart")

        # 6. Intentional re-ingest: explicit worktree reindex restores doc under new content without resurrecting note;
        #    explicit note edit re-ingests the note under its updated body.
        (alpha_dir / "README.md").write_text(
            f"Alpha worktree guide: {doc_v3} intentionally re-ingested after restart.\n"
        )
        req("POST", f"/api/projects/{alpha_id}/index-code", expect=200)
        st, reingested_doc = get_memory(alpha_doc_key)
        require(st == 200 and doc_v3 in reingested_doc["text"] and doc_v2 not in reingested_doc["text"], "intentional worktree re-ingest failed")
        require(alpha_doc_key in search_keys(doc_v3), "re-ingested doc not in recall")
        require(alpha_doc_key in fts_keys(doc_v3), "re-ingested doc not in FTS")
        require(get_memory(alpha_note_key)[0] == 404, "worktree reindex must not resurrect forgotten project note")

        req(
            "PUT",
            f"/api/projects/{alpha_id}/notes/{alpha_note['id']}",
            {"body": f"Alpha note re-ingested: {note_v2} after explicit edit.", "expectedUpdatedAt": alpha_note["versionToken"]},
            expect=200,
        )
        reingested_note = wait_for_memory(alpha_note_key, note_v2)
        require(note_v1 not in reingested_note["text"], "old forgotten note text leaked into re-ingested note")
        require(alpha_note_key in search_keys(note_v2), "re-ingested note not in recall")
        require(alpha_note_key not in search_keys(note_v1), "old forgotten note token still matched recall")
        require(get_memory(beta_doc_key)[0] == 200 and get_memory(beta_note_key)[0] == 200, "unrelated beta memories not retained at end")
        require(common["sha"](daemon) == candidate_sha256, "daemon binary changed during run")

        return {
            "ok": True,
            "candidateSha256": candidate_sha256,
            "sources": {
                "codeMap": alpha_code_mem.get("source"),
                "worktreeDoc": alpha_doc_mem.get("source"),
                "projectNote": alpha_note_mem.get("source"),
            },
            "keys": {
                "alphaCode": alpha_code_key,
                "alphaDoc": alpha_doc_key,
                "alphaNote": alpha_note_key,
                "betaDoc": beta_doc_key,
                "betaNote": beta_note_key,
            },
            "invariants": {
                "multiSourceIndexedAndSearchable": True,
                "crossProjectScopedIsolation": True,
                "inPlaceEditReplacedWithoutDuplicate": True,
                "exactKeyForgetVerifiedAndIdempotent": True,
                "derivedForgetPreservedSourceArtifacts": True,
                "unrelatedMemoriesRetained": True,
                "forgottenStayedGoneAfterRestart": True,
                "retainedSurvivedRestart": True,
                "intentionalWorktreeReingestIsolatedFromForgottenNote": True,
                "intentionalNoteEditReingested": True,
            },
        }
    finally:
        common["stop_group"](process)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--daemon", required=True, type=Path)
    parser.add_argument("--dylibs", required=True, type=Path)
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="permagent-brain-reindex-", dir="/private/tmp") as temp:
            receipt = run(args.daemon.resolve(), args.dylibs.resolve(), Path(temp))
    except Exception as exc:
        print(json.dumps({"ok": False, "error": f"{type(exc).__name__}: {exc}"}, indent=2))
        sys.exit(1)
    print(json.dumps(receipt, indent=2))
