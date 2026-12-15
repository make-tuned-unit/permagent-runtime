#!/usr/bin/env python3
"""Offline paired audit of archived polyglot_bench.py Python evidence.

python3 scripts/bench/polyglot_audit.py --output target/credibility/polyglot-audit.json
Reads JSON only. No test execution, provider calls, database or pricing lookup.
"""
import argparse
import hashlib
import json
import math
import random
import re
from pathlib import Path

RESULTS = Path(__file__).resolve().parent / "results" / "polyglot"
METHOD = ("agent's solution file(s) copied into a pristine copy of the exercise; "
          "suite's own tests run there")
TOTALS = ("calls", "estimated_price_calls", "input_tokens", "output_tokens",
          "cache_read_tokens", "cache_write_tokens", "tool_calls")
SHA256 = re.compile(r"[0-9a-f]{64}")
TESTS = re.compile(r"^Ran (\d+) tests? in [\d.]+s\s+(OK|FAILED \([^\n]+\))\s*\Z", re.M)


def read(path):
    raw = path.read_bytes()
    data = json.loads(raw)
    if not isinstance(data, dict):
        raise ValueError(f"Expected JSON object in {path.name}")
    return data, hashlib.sha256(raw).hexdigest()


def count(x):
    return type(x) is int and x >= 0


def amount(x):
    return type(x) in (float, int) and math.isfinite(x) and x >= 0


def wilson(k, n):
    z = 1.95996398454
    p = k / n
    center = p + z * z / (2 * n)
    margin = z * math.sqrt((p * (1 - p) + z * z / (4 * n)) / n)
    return [round((center + sign * margin) / (1 + z * z / n), 6) for sign in (-1, 1)]


def paired(left, right, seed):
    """Keep both observations for a task together in every resample."""
    a, b = left["tasks"], right["tasks"]
    wins = [sum(x[t]["passed"] and not y[t]["passed"] for t in a) for x, y in ((a, b), (b, a))]
    discordant = sum(wins)
    p = min(1, 2 * sum(math.comb(discordant, k) for k in range(min(wins) + 1)) / 2**discordant)
    pairs = [(a[t]["cost_usd"], a[t]["passed"], b[t]["cost_usd"], b[t]["passed"]) for t in a]
    rng = random.Random(seed)
    deltas = []
    draws = 10_000
    for _ in range(draws):
        ca, sa, cb, sb = map(sum, zip(*rng.choices(pairs, k=len(pairs))))
        if sa and sb:
            deltas.append(ca / sa - cb / sb)
    deltas.sort()
    # A resample with zero solves has no defined cost per solve. Do not
    # condition the interval on silently dropping those samples.
    interval = [round(deltas[i], 6) for i in (249, 9749)] if len(deltas) == draws else None
    delta = None
    if left["solved"] and right["solved"]:
        delta = left["total_cost_usd"] / left["solved"] - right["total_cost_usd"] / right["solved"]
    return {
        "left_only_solved": wins[0], "right_only_solved": wins[1],
        "both_solved": left["solved"] - wins[0], "neither_solved": len(a) - wins[0] - right["solved"],
        "mcnemar_exact_two_sided_p": round(p, 6),
        "left_minus_right_cost_per_solved_usd": round(delta, 6) if delta is not None else None,
        "paired_bootstrap_percentile_95_usd": interval, "draws": draws,
        "seed": seed, "undefined_draws": draws - len(deltas),
    }


def audit(root=RESULTS):
    manifest, digest = read(root / "manifest.json")
    files = sorted(d for d in root.iterdir() if d.is_dir() and not d.name.startswith("."))
    tasks = {t["name"]: t for t in manifest["tasks"]}
    n = len(tasks)
    if len(files) != 2 or not n or n != len(manifest["tasks"]) or n != manifest["n_selected"]:
        raise ValueError("Expected two label directories and exactly n_selected unique tasks")
    if (manifest["suite"] != "aider-polyglot" or manifest["lang"] != "python"
            or manifest["test_cmd"][1:] != ["-m", "unittest", "discover", "-p", "*_test.py"]
            or not count(manifest["seed"]) or n > manifest["population_size"]
            or not all(re.fullmatch("[0-9a-f]{40}", manifest[k]) for k in ("suite_sha", "harness_sha"))):
        raise ValueError("Expected pinned Python Aider Polyglot manifest with unittest discovery")
    for name, t in tasks.items():
        if not re.fullmatch(r"[a-z0-9_-]+", name) or t["lang"] != "python":
            raise ValueError("Invalid Python task name or language")
        for field, key in (("test_files", "test_sha256"), ("solution_files", "stub_sha256")):
            hashes = t[key]
            if (not t[field] or set(hashes) != set(t[field])
                    or not all(SHA256.fullmatch(h) for h in hashes.values())):
                raise ValueError(f"{name}: incomplete {key}")

    issues, runs, sessions, protocols, recipes, sizes = [], {}, set(), set(), {}, {}
    for folder in files:
        label = folder.name
        observed = {path.stem for path in folder.glob("*.json")}
        if observed != tasks.keys():
            issues.append(f"{label}: manifest task mismatch {sorted(observed ^ tasks.keys())}")
        rows, ledgers, requested, models = {}, [], set(), set()
        for name in sorted(observed & tasks.keys()):
            r, sha = read(folder / f"{name}.json")
            g, l = r.get("grade") or {}, r.get("ledger") or {}
            key = f"{label}/{name}"
            if (r["label"], r["task"]) != (label, name):
                issues.append(f"{key}: label or task mismatch")
            if not r["provider_requested"] or not r["model_requested"]:
                issues.append(f"{key}: missing requested model or provider")
            if not count(r["max_turns"]) or r["max_turns"] == 0:
                issues.append(f"{key}: invalid max turns")
            requested.add((r["provider_requested"], r["model_requested"]))
            protocols.add((r["base_recipe_sha256"], r["max_turns"]))
            recipe = r["recipe_sha256"]
            if (not SHA256.fullmatch(recipe) or not SHA256.fullmatch(r["base_recipe_sha256"])
                    or recipes.setdefault(name, recipe) != recipe):
                issues.append(f"{key}: invalid or unmatched recipe")
            passed = g.get("passed")
            result = TESTS.search(g.get("test_output_tail", ""))
            tests = int(result[1]) if result else 0
            if (type(passed) is not bool or not tests or passed != (result[2] == "OK")
                    or sizes.setdefault(name, tests) != tests or g.get("method") != METHOD
                    or g.get("test_files_tampered") != {} or g.get("test_timeout") is not False
                    or not isinstance(g.get("missing_solution_files"), list)
                    or not isinstance(g.get("solution_files_untouched"), list)
                    or (passed and (g["missing_solution_files"] or g["solution_files_untouched"]))):
                issues.append(f"{key}: inconsistent or missing test evidence")
            if r.get("timed_out") is not False or r.get("exit_code") != 0:
                issues.append(f"{key}: timeout or failed process")
            session = l.get("session_id")
            cost, sub = l.get("cost_usd"), l.get("subagent_cost_usd")
            served = l.get("models_used")
            # Legacy ledger SUM used COALESCE(...,0). A recorded zero alone
            # cannot distinguish unknown prices from a genuinely free call.
            valid = (l.get("db_found") is True and isinstance(session, str) and session
                     and session not in sessions
                     and all(count(l.get(k)) for k in TOTALS) and l["calls"] > 0
                     and l["estimated_price_calls"] == 0 and amount(cost) and cost > 0
                     and amount(sub) and sub <= cost and isinstance(served, list)
                     and served and all(isinstance(m, str) and re.fullmatch(r"[^/ ]+/\S+", m) for m in served))
            if not valid:
                issues.append(f"{key}: missing, estimated, duplicate or ambiguous accounting")
            else:
                ledgers.append(l)
                models.update(served)
                sessions.add(session)
            rows[name] = dict(sha256=sha, recipe_sha256=recipe, passed=passed, tests=tests,
                              untouched=g.get("solution_files_untouched"),
                              tampered=g.get("test_files_tampered"), cost_usd=cost if valid else None)
        if len(requested) != 1 or len(models) != 1:
            issues.append(f"{label}: missing or mixed requested or ledger models")
        complete = len(ledgers) == n
        solved = sum(row["passed"] is True for row in rows.values())
        cost = round(math.fsum(l["cost_usd"] for l in ledgers), 6) if complete else None
        runs[label] = {
            "requested": sorted("/".join(pair) for pair in requested), "ledger_models": sorted(models),
            "tasks": rows, "recorded_passes": solved, "accounted_tasks": len(ledgers),
            "tests_reported": sum(row["tests"] for row in rows.values()),
            "tasks_with_untouched_files": sum(bool(row["untouched"]) for row in rows.values()),
            "tasks_with_test_changes": sum(bool(row["tampered"]) for row in rows.values()),
            "totals": {k: sum(l[k] for l in ledgers) for k in TOTALS} if complete else None,
            "total_cost_usd": cost, "subagent_cost_included_usd":
                round(math.fsum(l["subagent_cost_usd"] for l in ledgers), 6) if complete else None,
        }
    if len(protocols) != 1:
        issues.append("Base recipe or max turns differ")
    ordered = list(runs.values())
    if ordered[0]["ledger_models"] == ordered[1]["ledger_models"]:
        issues.append("Ledger models do not distinguish the two labels")
    for row in ordered:
        solved = row["recorded_passes"] if not issues else None
        row["solved"] = solved
        row["pass_fraction_wilson_95"] = wilson(solved, n) if not issues else None
        row["cost_per_solved_usd"] = round(row["total_cost_usd"] / solved, 6) if solved else None
    return {
        "status": "blocked" if issues else "historical_pilot_only", "issues": issues,
        "manifest_sha256": digest,
        "manifest": {k: manifest[k] for k in ("suite", "suite_sha", "harness_sha", "lang",
                                               "seed", "n_selected", "population_size", "created_at")},
        "protocols": [dict(base_recipe_sha256=h, max_turns=m) for h, m in sorted(protocols)],
        "left_right": list(runs), "runs": runs,
        "paired": paired(*ordered, manifest["seed"]) if not issues else None,
        "limitations": [
            "Historical Python sample, one attempt per model per task. No current harness, full-suite, leaderboard or external agent comparison.",
            "Checks archived JSON consistency only. No independent rerun or authentication of tests, recipes, binaries, ledger calls or invoices.",
            "Ledger USD includes failures and subagents once. Requested aliases can differ from recorded models. Missing or ambiguous prices block comparison.",
            "Intervals describe task sampling uncertainty only. Small samples and no repeat trials cannot establish superiority.",
        ],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--results", type=Path, default=RESULTS)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    try:
        result = audit(args.results)
        text = json.dumps(result, indent=2, sort_keys=True, allow_nan=False) + "\n"
        if args.output:
            args.output.parent.mkdir(parents=True, exist_ok=True)
            args.output.write_text(text, encoding="utf-8")
        else:
            print(text, end="")
    except (OSError, KeyError, TypeError, ValueError) as e:
        parser.error(str(e))
    return int(bool(result["issues"]))


if __name__ == "__main__":
    raise SystemExit(main())
