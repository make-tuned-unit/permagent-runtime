#!/usr/bin/env python3
"""Run role-specific Rust tests against disposable projects on macOS.

Pass the two executables printed by cargo test --lib --no-run for permagent
and permagent-daemon. An ignored test never counts as a successful check.
"""

import argparse
import json
import re
import subprocess
import tempfile
import time
from pathlib import Path


# Match entire Rust module paths. Narrow the large shared engine modules by
# behavior. Keep online inference separate from these offline checks.
EXT = "agents::platform_extensions::"
CHECKS = {
    "Watcher": ("watcher_insights", "stale_signal_names a_single_stale no_stale_cards quiet_review_is "
                "composer_output_is_capped unchanged_evidence_is_silent stale_query_excludes"),
    "Guard": ("security_autopatch", "gate_failure gate_env free_slots cleared_requires unconfirmed_gate "
              "settings_read sort_first copy_is_plain"),
    "Concierge": ("concierge", ""),
    "Onboarding Coach": ("agents::self_knowledge::usage agents::self_knowledge::teachable", ""),
    "Playbook": ("playbook::synthesis", ""),
    "Forecaster": ("forecaster::baseline forecaster::backtest forecaster::brief forecaster::store "
                   + EXT + "forecaster", ""),
    "Reader": ("reader reader::docx reader::garble", ""),
    "Trader": ("polybot", ""),
    "Picker": ("picker pick_loop", ""),
    "Financier": ("financier_close " + EXT + "finance", ""),
    "Initiative": ("initiative::tick initiative::emit initiative::gate initiative::command_counter "
                   "initiative::driver", ""),
    "Steward": ("steward::git_health steward::hygiene steward", ""),
    "Henry": ("goal_state " + EXT + "orchestrator", "select_ nudge_ execution_receipt_persist retry_evidence "
              "headless_policy dispatch_ranked dispatcher_ claim_prevents worker_selection"),
    "Permagent": (EXT + "goal_engine", "internal_subagent internal_worker internal_run worktree_scope_brief "
                  "prepare_does_not_spawn resolve_internal_isolation watchdog_clean_exit watchdog_idle_with "
                  "concise_worker_prompt"),
    "Reviewer integrity": (EXT + "reviewer_integrity", ""),
    "Reviewer decisions": (EXT + "orchestrator " + EXT + "orchestrator::r65a_tests",
                           "native_reviewer reviewer_assignment reviewer_served_model unparseable_reviewer "
                           "incomplete_reviewer the_reviewer_scores reviewer_of_a_post reviewer_input_lists "
                           "o1_an_unparseable stronger_reviewer_and uncertain_escalates"),
    "Coding adapters": ("config::agent_identity " + EXT + "goal_engine",
                        "external_cli external_worker_session claude codex cursor antigravity default_roster "
                        "external_roster default_external prompt_token_substitution"),
    "Grower": ("growth::sweep growth::metrics growth::power growth::recommendation growth::two_step", ""),
    "Council": ("council::deliver council::debate council::membership council::verdict council::plan", ""),
    "Librarian": (" ".join(EXT + s for s in ("librarian", "librarian_entities", "librarian_adjudicator")), ""),
    "Scheduler": ("scheduler", ""),
    "Health": ("agent_health", ""),
}


def select(names, modules, filters):
    prefixes = [m if m.endswith("_tests") else m + "::tests" for m in modules.split()]
    for name in names:
        module, _, test = name.rpartition("::")
        if module in prefixes and "live_ollama" not in test:
            if not filters or any(f in test for f in filters.split()):
                yield name


def fixture(base):
    repo = base / "project"
    repo.mkdir()
    bins = base / "bin"
    bins.mkdir()
    for tool in ("git", "node"):
        tool_path = Path("/opt/homebrew/bin", tool)
        if tool_path.is_file():
            (bins / tool).symlink_to(tool_path)
    env = dict(HOME=str(base), TMPDIR=str(base), PERMAGENT_PATH_ROOT=str(base),
               PERMAGENT_DISABLE_KEYRING="1", GIT_CONFIG_NOSYSTEM="1",
               GIT_CONFIG_GLOBAL=str(base / "fixture.gitconfig"), LANG="en_US.UTF-8",
               PATH=f"{bins}:/usr/bin:/bin:/usr/sbin:/sbin",
               XDG_DATA_HOME=str(base / "data"), XDG_CACHE_HOME=str(base / "cache"),
               XDG_CONFIG_HOME=str(base / "config"))
    (base / "fixture.gitconfig").write_text("[user]\nname = Fixture\nemail = fixture@example.invalid\n")
    for args in (["init", "-q"], ["commit", "--allow-empty", "-qm", "Fixture baseline"]):
        subprocess.run(["git", *args], cwd=repo, env=env, capture_output=True, check=True)
    policy = base / "isolated.sb"
    policy.write_text(f"""(version 1)
(allow default)
(deny file-write*)
(allow file-write* (subpath "{base}") (literal "/dev/null") (literal "/dev/tty"))
(deny network*)
(allow network-bind (local ip "localhost:*"))
(allow network-inbound (local ip "localhost:*"))
(allow network-outbound (remote ip "localhost:*"))
(deny network-outbound (remote ip "localhost:3001") (remote ip "localhost:11434") (remote ip "localhost:8081"))
""")
    return ["/usr/bin/sandbox-exec", "-f", policy], dict(env=env, cwd=repo, text=True, capture_output=True)


def run_group(binary, modules, filters):
    with tempfile.TemporaryDirectory(prefix="agent-check-", dir="/private/tmp") as tmp:
        command, kwargs = fixture(Path(tmp))
        command.append(binary)
        listing = subprocess.run(command + ["--list"], timeout=30, check=True, **kwargs)
        names = [line[:-6] for line in listing.stdout.splitlines() if line.endswith(": test")]
        results = {}
        for case in select(names, modules, filters):
            start = time.monotonic()
            try:
                run = subprocess.run(command + ["--exact", case, "--test-threads=1"], timeout=75, **kwargs)
                match = re.search(r"^test .+? \.\.\. (ok|ignored)\b", run.stdout, re.M)
                status = match[1] if match and run.returncode == 0 else "failed"
                if status == "failed":
                    print(case, (run.stdout + run.stderr)[-1000:].replace(tmp, "<fixture>"), flush=True)
            except subprocess.TimeoutExpired:
                status = "timeout"
            results[case] = {"status": status, "ms": round((time.monotonic() - start) * 1000, 2)}
        return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("core", type=Path)
    parser.add_argument("server", type=Path)
    parser.add_argument("receipt", type=Path)
    parser.add_argument("--role", choices=CHECKS, action="append")
    args = parser.parse_args()
    args.receipt.parent.mkdir(parents=True, exist_ok=True)
    failed = False
    receipt = {}
    for role in args.role or CHECKS:
        binary = args.server if role == "Watcher" else args.core
        results = run_group(binary.resolve(strict=True), *CHECKS[role])
        passed = sum(r["status"] == "ok" for r in results.values())
        ignored = sum(r["status"] == "ignored" for r in results.values())
        print(f"{role}: {passed} passed, {ignored} ignored, {len(results)-passed-ignored} failed", flush=True)
        failed |= passed == 0 or passed + ignored != len(results)
        receipt[role] = results
        args.receipt.write_text(json.dumps(receipt, indent=2) + "\n")
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
