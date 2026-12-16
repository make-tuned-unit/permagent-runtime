#!/usr/bin/env python3
"""Validate archived SWE-arm-30 runs offline. Use --export for private JSONL.

Default to r44-parity-c2. Use --arm pair only with both original archives.
With only the private C2 export, --verify-export checks its review-time pins.

The first 30 pinned instances form the entire development core. Six spares
are excluded. These two runs have complete archived predictions, passed their
original cost audits and have zero archived fetch flags. Parity-d had a fetch.
The higher-scoring r45-heldout-dsr used a different slice, had four fetch
flags and an unsettled call. Neither is substituted into this comparison.
"""
import argparse
import hashlib
import json
import math
import os
import re
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ARCHIVE = Path.home() / "Developer/permagent-harness-benchmarks-20261025"
DATASET = ROOT / "crates/permagent-eval/benchmarks/swe-arm-30.instances.jsonl"
REVISION = "78f471bf655a3137b2e8a75af1501690ec009ec3"
DATASET_SHA = "548708a32c1c936b98882377cc9f97857f3455f020c4dbae2c83bc4d8072934c"
C2_EXPORT_SHA = "08c98012c5fa57df992f1d448f22c04fdac64ea6cc0a40a6719be1e04cf289a2"
# SHA-256 of independent audit, archived fetch summary, and sorted verdict
# directory manifest. These pins bind retained files as of this review. Only
# report.json and completion-receipt.json were hashed in the original audit.
PINS = {
    "r44-parity-c2": (
        "ad32114d2c95b3dfec7434b8279f056a79e8aef8dd37ecb8dcd68ebe8aa759d1",
        "acbb4c44921df481301e09d78a5fd61ef505fbe00c8702737ffb3cdbffccf6d6",
        "e67b1793b1ba95e79c5362495f8a457ab73837b5d4186c52d218b9d064b5ace8",
    ),
    "r44-parity-e": (
        "b88c4da10a5508032d8286af468ae5dc75df93278712ece432539a060ad0608b",
        "0847cc9234d460ac88acf68f10f390483b01c8055d6d621ae48ff5125af36344",
        "74f8999e965de7471e315023fa65fdd5038e1f085c0345b26e018615eca69589",
    ),
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read(path):
    require(path.is_file() and not path.is_symlink(), f"missing or unsafe file {path.name}")
    return path.read_bytes()


def checked(path, digest):
    data = read(path)
    require(sha(data) == digest, f"hash mismatch for {path.name}")
    return json.loads(data)


def index(rows, field):
    result = {row[field]: row for row in rows}
    require(len(result) == len(rows), f"duplicate {field}")
    return result


def core():
    data = read(DATASET)
    require(sha(data) == DATASET_SHA, "SWE-arm-30 snapshot changed")
    rows = [json.loads(line) for line in data.splitlines()]
    require(len(index(rows, "instance_id")) == 36, "expected 30 core and 6 spare instances")
    return index(rows[:30], "instance_id")


def wilson(solved, total):
    z = 1.959963984540054
    p = solved / total
    center = solved + z*z / 2
    radius = z * math.sqrt(total * p * (1 - p) + z*z / 4)
    return [max(0, (center - radius) / (total + z*z)),
            min(1, (center + radius) / (total + z*z))]


def verdicts(directory, ids, digest):
    require(directory.is_dir() and not directory.is_symlink(), "missing or unsafe verdicts")
    files = {file.name: read(file) for file in sorted(directory.iterdir())}
    require(len(files) == 2 * len(ids), "expected one verdict and patch per task")
    rows = {}
    for name, raw in files.items():
        if not name.endswith(".json"):
            continue
        verdict = json.loads(raw)
        key = verdict["instance_id"]
        require(key in ids and key not in rows and name.startswith(key + "-"),
                f"unexpected or duplicate verdict for {key}")
        patch = files[Path(name).with_suffix(".patch").name]
        require(len(patch) == verdict["patch_bytes"], f"patch length mismatch for {key}")
        rows[key] = (verdict, patch, sha(raw))
    require(rows.keys() == ids, "incomplete verdicts")
    manifest = "".join(f"{sha(data)}  {name}\n" for name, data in files.items())
    require(sha(manifest.encode()) == digest, "verdict or patch hash mismatch")
    return rows


def validate_task(task, fixture, audit, archived, verdict, patch):
    key = task["task_id"]
    solved = task["solved"]
    require(archived["network_fetches"] == [], f"network fetch flagged for {key}")
    require(verdict["image"] == fixture["image"] and verdict["seed_commit"] == task["seed_commit"]
            and re.fullmatch(r"[a-f0-9]{40}", task["seed_commit"])
            and verdict["run_dir"].startswith(f"dschat-{key}-"), f"provenance mismatch for {key}")
    require(isinstance(solved, bool) and task["landed_resolved"] is solved
            and audit["solved"] is solved and archived["solved"] is solved
            and archived["oracle"] == task["oracle"] == ("pass" if solved else "fail")
            and archived["verdict"][0] == verdict["outcome"] == ("resolved" if solved else "unresolved")
            and task["oracle_exit"] == (0 if solved else 1)
            and not task["oracle_timed_out"] and not task["harness_timed_out"]
            and task["infra_reason"] is None and task["category"] == "swe-bench"
            and task["best_of"] == 1 and task["attempts_dispatched"] >= 1,
            f"inconsistent outcome for {key}")
    passed = True
    for prefix, tests in (("f2p", "FAIL_TO_PASS"), ("p2p", "PASS_TO_PASS")):
        total = len(fixture[tests])
        count = verdict[prefix + "_passed"]
        require(verdict[prefix + "_total"] == total and 0 <= count <= total,
                f"test count mismatch for {key}")
        passed &= count == total
    if patch:
        require(verdict["patch_applied"] is True and passed == solved
                and patch.startswith(b"diff --git "), f"invalid landed verdict for {key}")
    else:
        require(not solved and not verdict["patch_applied"]
                and verdict["reason"] == "the agent produced no change",
                f"unexplained empty patch for {key}")
    cost = task["cost_usd"]
    require(type(cost) in (int, float) and math.isfinite(cost) and cost > 0
            and task["cost_estimated"] is False and task["ledger_rows"] > 0
            and cost == audit["cost_usd"] == archived["cost_usd"],
            f"invalid cost for {key}")
    require(task["provenance"]["returned_models"] == audit["returned_models"]
            and task["provenance"]["pipeline_mode"] == "single_owner", f"model mismatch for {key}")


def validate_arm(root, name, fixtures):
    audit_sha, archive_sha, verdict_sha = PINS[name]
    directory = root / name
    require(not directory.is_symlink() and not (root / "archive").is_symlink(), "unsafe archive")
    audit = checked(directory / "independent-arm-audit.json", audit_sha)
    archived = checked(root / "archive" / f"{name}.json", archive_sha)
    hashes = audit["evidence_hashes"]
    report = checked(directory / "report.json", hashes["report.json"])
    receipt = checked(directory / "completion-receipt.json", hashes["completion-receipt.json"])
    require(audit["audit_passed"] is True and audit["errors"] == [], f"{name} audit failed")
    tier, = report["tiers"]
    provenance, = report["provenance"]["tiers"]
    require(receipt["run_id"] == archived["arm"] == name and receipt["exit_code"] == 0
            and receipt["binary_sha256"] == report["provenance"]["permagent_bin_sha256"]
            and tier["provider"] == provenance["provider"] == "custom_deepseek"
            and tier["model"] == provenance["requested_model"] == "deepseek-chat"
            and provenance["pipeline_mode"] == "single_owner" and tier["pinned_packs"] is True,
            f"{name} provenance mismatch")
    ids = fixtures.keys()
    tasks = index(tier["tasks"], "task_id")
    audited = index(audit["per_task"], "task_id")
    tasklist = read(directory / "tasklist.txt")
    require(tasklist.decode().splitlines() == receipt["tasks"] == list(tasks)
            and tasks.keys() == audited.keys() == archived["tasks"].keys() == ids,
            f"{name} task set mismatch")
    results = verdicts(directory / "verdicts", ids, verdict_sha)
    predictions, records = [], []
    for key in sorted(ids):
        verdict, patch, verdict_hash = results[key]
        task = tasks[key]
        validate_task(task, fixtures[key], audited[key], archived["tasks"][key], verdict, patch)
        predictions.append({"instance_id": key, "model_name_or_path": f"Permagent-{name}",
                            "model_patch": patch.decode("utf-8")})
        records.append({"instance_id": key, "base_commit": fixtures[key]["base_commit"],
                        "seed_commit": task["seed_commit"], "image": verdict["image"],
                        "solved": task["solved"], "cost_usd": task["cost_usd"],
                        "attempts_dispatched": task["attempts_dispatched"],
                        "verdict_sha256": verdict_hash, "patch_sha256": sha(patch),
                        "patch_bytes": len(patch)})
    total = len(tasks)
    solved = sum(row["solved"] for row in records)
    spend = math.fsum(row["cost_usd"] for row in records)
    calls = sum(row["ledger_rows"] for row in tasks.values())
    summary = tier["summary"]
    require(summary == archived["summary"] and summary["total"] == summary["attempted"]
            == audit["tasks"] == total and summary["not_run"] == summary["provider_refused"] == 0
            and summary["solved"] == summary["resolved_landed"] == audit["solved"] == solved
            and math.isclose(summary["pass_rate"], solved / total)
            and not summary["any_cost_unknown"] and not summary["any_estimated"],
            f"{name} summary mismatch")
    require(len(audit["governor_states"]) == 1, f"{name} missing or unsettled calls")
    state, = audit["governor_states"]
    require(state[0] == "settled" and state[1] == audit["settled_calls"] == calls
            and all(math.isclose(spend, amount, rel_tol=1e-12) for amount in
                    (state[2], audit["recorded_spend_usd"], summary["total_cost_usd"]))
            and all(math.isclose(spend / solved, amount, rel_tol=1e-12) if solved else amount is None
                    for amount in (summary["dollars_per_solved"], audit["dollars_per_solved"])),
            f"{name} spend mismatch")
    data = "".join(json.dumps(row, sort_keys=True) + "\n" for row in predictions).encode()
    return {
        "arm": name, "run_id": report["run_id"], "generated_at": report["generated_at"],
        "binary_sha256": receipt["binary_sha256"], "evaluator_sha256": receipt["evaluator_sha256"],
        "requested_model": tier["model"], "returned_models": provenance["returned_models"],
        "worker_dispatches": sum(row["attempts_dispatched"] for row in records),
        "settled_calls": calls, "attempted": total, "solved": solved, "rate": solved / total,
        "wilson_95": wilson(solved, total), "total_cost_usd": spend,
        "failed_cost_usd": math.fsum(row["cost_usd"] for row in records if not row["solved"]),
        "cost_per_solved_usd": spend / solved if solved else None,
        "empty_predictions": sum(not row["patch_bytes"] for row in records),
        "archived_fetch_flags": 0, "sha256": {
            "audit": audit_sha, "archive": archive_sha, "verdict_manifest": verdict_sha,
            "tasklist": sha(tasklist), "predictions": sha(data), **hashes,
        }, "tasks": records,
    }, data


def evaluate(root, selection):
    fixtures = core()
    names = PINS if selection == "pair" else [selection]
    runs = [validate_arm(root, name, fixtures) for name in names]
    return package(runs, selection)


def package(runs, selection):
    arms = [arm for arm, _ in runs]
    files = {f"{arm['arm']}.predictions.jsonl": data for arm, data in runs}
    evidence = {
        "scope": "Historical SWE-bench Verified development subset swe-arm-30. Unofficial.",
        "dataset": "SWE-bench/SWE-bench_Verified", "revision": REVISION,
        "instances_sha256": DATASET_SHA, "arms": arms,
        "limitations": [
            "Repeated diagnostic tasks. Wilson intervals are descriptive. No held-out or release claim.",
            "Historical binaries and dispatch counts. No causal or current performance claim.",
            "Archived fetch flags cannot establish network isolation. No fresh grading or invoice check.",
            "Patch hashes pin retained bytes at review time. Original audits hashed reports and receipts.",
        ],
    }
    if selection == "pair":
        left, right = arms
        require(left["run_id"] != right["run_id"] and all(left[k] == right[k] for k in
                ("evaluator_sha256", "requested_model", "returned_models")), "incomparable arms")
        a, b = ({t["instance_id"] for t in arm["tasks"] if t["solved"]} for arm in arms)
        evidence["paired"] = {"both": len(a & b), "c2_only": len(a - b), "e_only": len(b - a),
                              "neither": left["attempted"] - len(a | b)}
    files[f"{selection}.evidence.json"] = (json.dumps(evidence, indent=2, sort_keys=True) + "\n").encode()
    return evidence, files


def verify_export():
    """Check the exported record without making a new source-audit claim."""
    directory = ROOT / "target/credibility/swe"
    evidence = json.loads(read(directory / "r44-parity-c2.evidence.json"))
    arm, = evidence["arms"]
    require(sha(json.dumps(arm, sort_keys=True).encode()) == C2_EXPORT_SHA,
            "C2 evidence differs from reviewed export")
    data = read(directory / "r44-parity-c2.predictions.jsonl")
    require(sha(data) == arm["sha256"]["predictions"], "predictions hash mismatch")
    require(evidence == package([(arm, data)], "r44-parity-c2")[0], "metadata mismatch")
    tasks = index(arm["tasks"], "instance_id")
    predictions = index([json.loads(line) for line in data.splitlines()], "instance_id")
    fixtures = core()
    require(tasks.keys() == predictions.keys() == fixtures.keys(), "prediction set mismatch")
    for key, task in tasks.items():
        require(task["base_commit"] == fixtures[key]["base_commit"]
                and task["image"] == fixtures[key]["image"]
                and task["patch_sha256"] == sha(predictions[key]["model_patch"].encode()),
                f"export mismatch for {key}")
    return evidence


def export(files):
    directory = ROOT
    for part in ("target", "credibility", "swe"):
        directory /= part
        require(not directory.is_symlink(), "refusing symlink in private export path")
        directory.mkdir(mode=0o700, exist_ok=True)
    for name, data in files.items():
        with tempfile.NamedTemporaryFile(dir=directory, delete=False) as temp:
            try:
                temp.write(data)
                temp.close()
                os.replace(temp.name, directory / name)
            finally:
                Path(temp.name).unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive-root", type=Path, default=DEFAULT_ARCHIVE)
    parser.add_argument("--arm", choices=[*PINS, "pair"], default="r44-parity-c2")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--export", action="store_true", help="write private files to target/credibility/swe")
    mode.add_argument("--verify-export", action="store_true", help="verify only the reviewed C2 export")
    args = parser.parse_args()
    try:
        if args.verify_export:
            if args.arm != "r44-parity-c2":
                parser.error("--verify-export is only available for r44-parity-c2")
            evidence = verify_export()
            evidence["verification"] = "Private export only. Original archives were not rechecked."
        else:
            evidence, files = evaluate(args.archive_root, args.arm)
            if args.export:
                export(files)
        for arm in evidence["arms"]:
            del arm["tasks"]
        print(json.dumps(evidence, indent=2))
    except (OSError, KeyError, IndexError, TypeError, ValueError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
