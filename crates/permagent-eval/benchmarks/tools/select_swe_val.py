#!/usr/bin/env python3
"""Pre-registered seeded draw of SWE-bench Verified validation tasks, disjoint from every
existing slice (TASK_SET_EXPANSION_PLAN_2026-10-14.md steps 1-2).

Eligibility is select_swe_arm.py's: Verified rows, difficulty easy or medium, repos not in
{matplotlib, xarray, scikit-learn}, test lists agreeing across the two dataset copies, an
arm64 image on ghcr. Then every id in any benchmarks/swe-arm-*.instances.jsonl (and any
--also-exclude JSON file's ids) is removed.

Draw: random.Random(20261014).sample(sorted eligible ids, 120). First 100 = core (locked
validation candidates), next 20 = ordered spares. Headline reserve: random.Random(20261015)
.sample(sorted eligible ids minus the 120, 100); written, never materialized.

    python select_swe_val.py --benchmarks-dir .. [--also-exclude SCREEN_SET.json]
"""
from __future__ import annotations

import argparse
import glob
import hashlib
import json
import os
import random
from concurrent.futures import ThreadPoolExecutor

import pandas as pd
import requests
import yaml
from huggingface_hub import hf_hub_download

# Source of truth for task rows: the SWE-bench org copy ships the per-instance
# `eval_script` and `log_parser` the judge replays, pinned here.
VERIFIED = ("SWE-bench/SWE-bench_Verified", "78f471bf655a3137b2e8a75af1501690ec009ec3")
# The copy named in huggingface-benchmarks.yaml; cross-checked row by row.
VERIFIED_PRINCETON = ("princeton-nlp/SWE-bench_Verified", "c104f840cc67f8b6eec6f759ebc8b2693d585d4a")
MINI = ("MariusHobbhahn/swe-bench-verified-mini", "b316c349947c29963fce3f4a65967c9807a4b673")
PARQUET = "data/test-00000-of-00001.parquet"

EXCLUDED_REPOS = {"scikit-learn/scikit-learn", "matplotlib/matplotlib", "pydata/xarray"}
EASY, MEDIUM = "<15 min fix", "15 min - 1 hour"
EASY, MEDIUM = "<15 min fix", "15 min - 1 hour"
EXCLUDED_REPOS = {"scikit-learn/scikit-learn", "matplotlib/matplotlib", "pydata/xarray"}
VAL_SEED, RESERVE_SEED = 20261014, 20261015
N_CORE, N_SPARE, N_RESERVE = 100, 20, 100
IMAGE = "ghcr.io/epoch-research/swe-bench.eval.arm64.{iid}"
ACCEPT = ",".join([
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.v2+json",
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
])


def load(repo_rev):
    repo, rev = repo_rev
    path = hf_hub_download(repo, PARQUET, repo_type="dataset", revision=rev)
    return pd.read_parquet(path)


def as_list(v):
    return json.loads(v) if isinstance(v, str) else list(v)


def probe(iid: str) -> dict:
    """Manifest + config GET for the arm64 image (no layers are downloaded)."""
    name = f"epoch-research/swe-bench.eval.arm64.{iid}"
    tok = requests.get("https://ghcr.io/token", params={"scope": f"repository:{name}:pull"}, timeout=30).json()
    if "token" not in tok:
        return {"available": False}
    h = {"Authorization": f"Bearer {tok['token']}", "Accept": ACCEPT}
    r = requests.get(f"https://ghcr.io/v2/{name}/manifests/latest", headers=h, timeout=30)
    if r.status_code != 200:
        return {"available": False}
    m = r.json()
    cfg = requests.get(f"https://ghcr.io/v2/{name}/blobs/{m['config']['digest']}", headers=h, timeout=60).json()
    return {
        "available": cfg.get("architecture") == "arm64",
        "digest": r.headers["Docker-Content-Digest"],
        "compressed_bytes": sum(l["size"] for l in m.get("layers", [])),
        "workdir": cfg.get("config", {}).get("WorkingDir"),
    }



def ids_in(path):
    out = set()
    with open(path) as f:
        for line in f:
            if line.strip():
                out.add(json.loads(line)["instance_id"])
    return out


def collect_json_ids(o, found):
    if isinstance(o, str):
        if "__" in o and "-" in o.rsplit("__", 1)[-1]:
            found.add(o)
    elif isinstance(o, dict):
        for k, v in o.items():
            collect_json_ids(k, found)
            collect_json_ids(v, found)
    elif isinstance(o, list):
        for v in o:
            collect_json_ids(v, found)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--benchmarks-dir", required=True)
    ap.add_argument("--also-exclude", action="append", default=[], help="JSON file whose instance-id strings are excluded too")
    args = ap.parse_args()
    bdir = args.benchmarks_dir

    excluded = set()
    for p in sorted(glob.glob(os.path.join(bdir, "swe-arm-*.instances.jsonl"))):
        excluded |= ids_in(p)
    for p in args.also_exclude:
        found = set()
        collect_json_ids(json.load(open(p)), found)
        excluded |= found

    v, vp = load(VERIFIED), load(VERIFIED_PRINCETON)
    merged = v.merge(vp, on="instance_id", suffixes=("", "_p"))
    disagree = {
        r.instance_id for r in merged.itertuples()
        if sorted(as_list(r.FAIL_TO_PASS)) != sorted(as_list(r.FAIL_TO_PASS_p))
        or sorted(as_list(r.PASS_TO_PASS)) != sorted(as_list(r.PASS_TO_PASS_p))
    }
    pool = v[~v.repo.isin(EXCLUDED_REPOS) & v.difficulty.isin([EASY, MEDIUM]) & ~v.instance_id.isin(disagree)].copy()
    print(f"rows in Verified: {len(v)}; after repo/difficulty/agreement filters (before arm64 probe): {len(pool)}")
    with ThreadPoolExecutor(16) as ex:
        images = dict(zip(pool.instance_id, ex.map(probe, pool.instance_id)))
    pool = pool[pool.instance_id.map(lambda i: images[i]["available"])]
    print(f"ELIGIBLE POOL BEFORE EXCLUSION (incl. arm64 image): {len(pool)}")
    print(f"existing ids to exclude: {len(excluded)} ({len(excluded & set(pool.instance_id))} of them in the pool)")
    pool = pool[~pool.instance_id.isin(excluded)]
    print(f"ELIGIBLE POOL AFTER EXCLUSION: {len(pool)}")
    for repo, g in pool.groupby("repo"):
        print(f"  {repo}: {len(g)}")

    ids = sorted(pool.instance_id)
    drawn = random.Random(VAL_SEED).sample(ids, N_CORE + N_SPARE)
    rest = sorted(set(ids) - set(drawn))
    reserve = random.Random(RESERVE_SEED).sample(rest, N_RESERVE)
    assert not set(drawn) & set(reserve) and not (set(drawn) | set(reserve)) & excluded

    def entry(iid, role):
        r = pool[pool.instance_id == iid].iloc[0]
        img = images[iid]
        return {
            "instance_id": iid, "role": role, "repo": r.repo, "difficulty": r.difficulty,
            "version": str(r.version), "base_commit": r.base_commit,
            "log_parser": r.log_parser,
            "image": IMAGE.format(iid=iid), "image_digest": img["digest"],
            "image_compressed_bytes": int(img["compressed_bytes"]),
            "fail_to_pass": len(as_list(r.FAIL_TO_PASS)), "pass_to_pass": len(as_list(r.PASS_TO_PASS)),
        }

    doc = {
        "id": "swe-val-120",
        "instances_file": "swe-val-120.instances.jsonl",
        "dataset": {"repo": VERIFIED[0], "revision": VERIFIED[1], "file": PARQUET},
        "cross_checked_against": {"repo": VERIFIED_PRINCETON[0], "revision": VERIFIED_PRINCETON[1]},
        "draw": {"seed": VAL_SEED, "method": "random.Random(seed).sample(sorted eligible ids, 120)",
                 "eligible_pool_after_exclusion": len(ids)},
        "excluded_repos": sorted(EXCLUDED_REPOS),
        "instances": [entry(i, "core") for i in drawn[:N_CORE]] + [entry(i, "spare") for i in drawn[N_CORE:]],
    }
    with open(os.path.join(bdir, "swe-val-120.yaml"), "w") as f:
        f.write("# SWE-val-120: pre-registered seeded draw (seed 20261014), disjoint from every swe-arm slice.\n"
                "# First 100 = core (validation candidates), next 20 = ordered spares. Generated by tools/select_swe_val.py.\n"
                "# Not gold/empty validated yet (no `validation` block).\n")
        yaml.safe_dump(doc, f, sort_keys=False, width=120)

    keep = ["instance_id", "repo", "base_commit", "environment_setup_commit", "version", "difficulty",
            "problem_statement", "hints_text", "created_at", "test_patch", "eval_script", "log_parser",
            "FAIL_TO_PASS", "PASS_TO_PASS"]

    def write_rows(path, id_list):
        with open(path, "w") as f:
            for iid in id_list:
                r = pool[pool.instance_id == iid].iloc[0]
                row = {k: (as_list(r[k]) if k in ("FAIL_TO_PASS", "PASS_TO_PASS") else r[k]) for k in keep}
                row["image"] = f"{IMAGE.format(iid=iid)}@{images[iid]['digest']}"
                f.write(json.dumps(row, sort_keys=True) + "\n")

    write_rows(os.path.join(bdir, "swe-val-120.instances.jsonl"), drawn)
    write_rows(os.path.join(bdir, "swe-headline-reserve-100.instances.jsonl"), reserve)
    print(f"wrote {len(drawn)} validation ids (100 core + 20 spare) and {len(reserve)} headline-reserve ids")


if __name__ == "__main__":
    main()
