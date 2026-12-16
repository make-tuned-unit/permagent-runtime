#!/usr/bin/env python3
"""Run the built-in coding harness offline against a fresh Git checkout."""

import argparse
from contextlib import closing
from http.server import HTTPServer
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import tempfile
import threading

from demo import MODEL, OFFLINE_PROFILE, PROFILE, SANDBOX, Replay


TASK = ("Change the default order export format. Ask me to choose between CSV and JSON "
        "before making any edits.")
QUESTION = "Should the default order export be CSV or JSON?"
DECISION = {
    "kind": "decision",
    "specific_ask": QUESTION,
    "why_blocked": "The requested default format changes what existing clients receive.",
    "options": [
        {"id": "csv", "label": "CSV", "consequence": "Export rows for spreadsheets."},
        {"id": "json", "label": "JSON", "consequence": "Export structured data for clients."},
    ],
    "resume": "auto",
}


class ChoiceReplay(Replay):
    """The real coordinator must expose escalate and execute the requested call."""

    def next_chunk(self, request):
        if request["model"] != MODEL or not request["stream"]:
            raise ValueError("Unexpected model or streaming mode.")
        step = self.server.step
        messages = request["messages"]
        history = [m for m in messages if m["role"] == "tool"]
        delta = {"role": "assistant"}
        if step == 0:
            names = {t["function"]["name"] for t in request["tools"]}
            if history or not {"orchestrator__escalate", "orchestrator__create_roadmap"} <= names:
                raise ValueError("The CLI did not expose the coding coordinator.")
            if not any(m["role"] == "user" and TASK in str(m["content"]) for m in messages):
                raise ValueError("The coding task did not reach the coordinator.")
            delta["tool_calls"] = [{
                "index": 0, "id": "ask_owner", "type": "function",
                "function": {"name": "orchestrator__escalate", "arguments": json.dumps(DECISION)},
            }]
            finish = "tool_calls"
        elif step == 1:
            if len(history) != 1 or history[0]["tool_call_id"] != "ask_owner":
                raise ValueError("Expected one escalation result.")
            result = history[0]["content"]
            if "Escalation recorded" not in result or QUESTION not in result:
                raise ValueError(f"Escalation was not recorded: {result[:350]}")
            self.server.receipt = result
            delta["content"] = "Waiting for your export format choice. No changes made."
            finish = "stop"
        else:
            raise ValueError("The coordinator continued after asking for a decision.")
        self.server.step += 1
        return {
            "id": f"choice-{step}", "object": "chat.completion.chunk", "created": 1,
            "model": MODEL, "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            "usage": {"prompt_tokens": 600, "completion_tokens": 30, "total_tokens": 630},
        }


def run(binary, root, fallback=False):
    repo = root / "order exports"
    repo.mkdir()
    profile = root / "profile"
    env = {
        "HOME": str(root), "TMPDIR": str(root), "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
        "PERMAGENT_PATH_ROOT": str(profile), "PERMAGENT_DISABLE_KEYRING": "1",
        "OPENAI_TIMEOUT": "5", "NO_COLOR": "1",
        "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1",
    }

    def command(*argv, expected=0):
        with subprocess.Popen(
            argv, cwd=repo, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, errors="replace", start_new_session=True,
        ) as child:
            try:
                output, diagnostics = child.communicate(timeout=45)
            except (subprocess.TimeoutExpired, KeyboardInterrupt):
                os.killpg(child.pid, signal.SIGKILL)
                raise
            if child.returncode != expected:
                raise RuntimeError(
                    f"Expected exit {expected}, got {child.returncode}. {(output + diagnostics)[-950:]}"
                )
            return output, diagnostics

    (repo / "README.md").write_text("Order exports support CSV and JSON.\n")
    command("git", "init", "-q")
    offline = (SANDBOX, "-D", f"WORKSPACE={root}", "-p",
               OFFLINE_PROFILE, str(binary))
    _, error = command(*offline, "code", "--auto", TASK, expected=1)
    if "first commit" not in error:
        raise RuntimeError(f"Expected first commit guidance. {error[-350:]}")
    command("git", "add", "README.md")
    command("git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
            "commit", "-qm", "Initial export contract")
    baseline, _ = command("git", "rev-parse", "HEAD")
    _, error = command(*offline, "code", "--auto", TASK, expected=1)
    if "permagent configure" not in error:
        raise RuntimeError(f"Expected model configuration guidance. {error[-350:]}")

    # A saved reviewer alone cannot authorize a metered coordinator on startup.
    # Deny every network connection and leave this failed launch in its own profile.
    saved = env.copy()
    try:
        env.update(PERMAGENT_PATH_ROOT=str(root / "offline profile"),
                   OLLAMA_HOST="http://127.0.0.1:1",
                   PERMAGENT_ROLE_REVIEW_PROVIDER="openai", PERMAGENT_ROLE_REVIEW_MODEL=MODEL)
        out, error = command(*offline, "code", "--auto", "--provider", "ollama",
                             "--model", "qwen2.5-coder:7b", TASK, expected=1)
        if "PERMAGENT_FALLBACKS" in out:
            raise RuntimeError("Startup diagnostic polluted stdout.")
        if "no authorized fallback is available" not in error or "PERMAGENT_FALLBACKS" not in error:
            raise RuntimeError(f"Missing offline coordinator guidance. {error[-650:]}")
        print("PASS: unreachable coordinator stopped before using the configured reviewer.")
    finally:
        env = saved

    with HTTPServer(("127.0.0.1", 0), ChoiceReplay) as server:
        server.step, server.failure, server.receipt = 0, None, None
        env["OPENAI_HOST"] = f"http://127.0.0.1:{server.server_port}"
        cli = (SANDBOX, "-D", f"WORKSPACE={root}", "-p", PROFILE.format(port=server.server_port),
               str(binary))
        thread = threading.Thread(target=server.serve_forever, args=(0.1,), daemon=True)
        thread.start()
        try:
            database = profile / "spectral" / "permagent.db"
            # No GOOSE_MODE override. The code shortcut must select auto mode itself.
            provider, model = "openai", MODEL
            if fallback:
                provider, model = "ollama", "qwen2.5-coder:7b"
                env.update(OLLAMA_HOST="http://127.0.0.1:1", PERMAGENT_FALLBACKS=f"openai/{MODEL}")
            _, diagnostics = command(
                *cli, "code", "--auto", "--provider", provider, "--model", model, TASK, expected=3
            )
            if fallback:
                if "ollama" not in diagnostics.lower() or MODEL not in diagnostics:
                    raise RuntimeError(f"Missing fallback receipt. {diagnostics[-500:]}")
                print("PASS: explicit fallback reached the named model on the local replay server.")
        except RuntimeError as error:
            if server.failure:
                raise RuntimeError(server.failure) from error
            raise
        finally:
            server.shutdown()
            thread.join()
        if server.failure or server.step != 2:
            raise RuntimeError(server.failure or "The coding CLI did not complete the escalation.")

    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        rows = db.execute("SELECT status FROM projects WHERE root_path = ?", (str(repo),)).fetchall()
        if rows != [("active",)]:
            raise RuntimeError("Expected the CLI to register the checkout exactly once.")
        decisions = db.execute(
            "SELECT id, kind, status, headline, payload_json, answer FROM decisions"
        ).fetchall()
        goals = db.execute("SELECT COUNT(*) FROM cards WHERE card_type = 'goal'").fetchone()[0]
    if len(decisions) != 1 or goals:
        raise RuntimeError(f"Expected one decision and no goals. Found {len(decisions)} and {goals}.")
    key, kind, status, question, payload, answer = decisions[0]
    if not key or key not in diagnostics or QUESTION not in diagnostics or "awaiting review" not in diagnostics.lower():
        raise RuntimeError("Expected 'awaiting review' and the stored decision ID on stderr.")
    if ((kind, status, question, answer) != ("choice", "open", QUESTION, None)
            or key not in server.receipt
            or [o["id"] for o in json.loads(payload)["options"]] != ["csv", "json"]):
        raise RuntimeError("Expected a real, unanswered CSV/JSON decision matching the tool receipt.")
    # Use declared candidates, with network denied, so the recommendation
    # cannot depend on credentials, a live Ollama server or a model call.
    models = ["anthropic/claude-haiku-4-5-20251001", "openai/gpt-5.4-mini", "custom_deepseek/deepseek-chat"]
    listing, _ = command(*offline, "packs", "recommend", "--models", ",".join(models), "--json")
    recommendation = json.loads(listing)
    if set(recommendation["considered"]) != set(models):
        raise RuntimeError(f"Unexpected candidate set. {listing[:500]}")
    choices = [r for r in recommendation["recommendations"] if r["model"]]
    if not choices or any(f'{r["provider"]}/{r["model"]}' not in models or not r["reason"]
                          or r["blended_cost_per_mtok"] <= 0 for r in choices):
        raise RuntimeError("Expected priced recommendations from declared candidates with reasons.")
    before, _ = command(*offline, "packs", "show", "--json")
    command(*offline, "packs", "apply", "--dry-run", "--models", ",".join(models))
    # Both tags share a family. The cloud deployment must not inherit the
    # downloaded model's zero-dollar cost, regardless of discovery order.
    local = "ollama/qwen3-coder:30b"
    cloud = "ollama/qwen3-coder:480b-cloud"
    for roster in ([cloud, local], [local, cloud], [cloud]):
        listing, _ = command(*offline, "packs", "recommend", "--models", ",".join(roster), "--json")
        result = json.loads(listing)
        if (cloud in result["considered"] or cloud in result.get("estimated_models", [])
                or cloud not in result["unknown_models"] + result.get("excluded_models", [])):
            raise RuntimeError("Hosted tag inherited local model pricing.")
        selected = [row for row in result["recommendations"] if row["model"]]
        if any(f'{row["provider"]}/{row["model"]}' != local for row in selected):
            raise RuntimeError("Hosted tag selected as a local worker.")
        if local in roster and not any(row["role"] == "mechanical" and row["floor_met"]
                                       and row["blended_cost_per_mtok"] == 0 for row in selected):
            raise RuntimeError("Eligible downloaded worker was not recommended.")
    print("PASS: packaged router separates downloaded models from cloud tags in both orders.")
    after, _ = command(*offline, "packs", "show", "--json")
    if json.loads(before) != json.loads(after):
        raise RuntimeError("Model assignment preview wrote live assignments.")
    print(f"PASS: {len(models)} declared models, {len(choices)} explained role choices, no pins changed.")

    changes, _ = command("git", "status", "--porcelain")
    head, _ = command("git", "rev-parse", "HEAD")
    if changes or head != baseline:
        raise RuntimeError("The repository changed before the owner's decision.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--fallback", action="store_true", help="Exercise an explicit startup fallback")
    args = parser.parse_args()
    binary = args.binary.resolve()
    if not binary.is_file() or not os.access(binary, os.X_OK) or not os.access(SANDBOX, os.X_OK):
        parser.error("An executable CLI and macOS sandbox-exec are required.")
    try:
        with tempfile.TemporaryDirectory(prefix="permagent-code-") as directory:
            run(binary, Path(directory).resolve(), args.fallback)
    except (OSError, RuntimeError, sqlite3.Error, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"Coding smoke test failed. {error}\n")
    print("PASS: permagent code --auto exited 3 with one open decision, no dispatch or edits.")


if __name__ == "__main__":
    main()
