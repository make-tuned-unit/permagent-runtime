#!/usr/bin/env python3
"""Measure held-out prediction interval coverage through the ordinary local Market API."""
import argparse
import datetime as dt
import json
import math
from pathlib import Path
import random
import runpy
import sqlite3
import statistics
import tempfile
import time
import uuid

shared = runpy.run_path(str(Path(__file__).with_name("forecaster-local-e2e.py")))
REGIMES = ("linear_trend", "local_level")


def generate(regime, seed):
    rng = random.Random(seed)
    level, slope, phase = rng.uniform(350, 500), rng.uniform(0.4, 1.2), rng.uniform(0, 2 * math.pi)
    values = []
    for i in range(217):
        level += slope
        if regime == "local_level":
            level += rng.gauss(0, 3.0)
        values.append(level + 18 * math.sin(2 * math.pi * i / 7 + phase) + rng.gauss(0, 3.0))
    return values


def score(samples):
    by_horizon = []
    for h in range(7):
        forecasts = [(row["forecast"], row["future"][h], row["naive"][h]) for row in samples]
        hits = sum(f["p10"][h] <= y <= f["p90"][h] for f, y, _ in forecasts)
        n = len(forecasts)
        if not n:
            continue
        p, z = hits / n, 1.96
        mid = (p + z*z/(2*n))/(1+z*z/n)
        delta = z*math.sqrt(p*(1-p)/n+z*z/(4*n*n))/(1+z*z/n)
        by_horizon.append({"horizon": h+1, "series": n, "covered": hits, "coverage": round(p, 4),
            "coverageWilson95": [round(mid-delta, 4), round(mid+delta, 4)],
            "meanWidth": round(statistics.mean(f["p90"][h] - f["p10"][h] for f, _, _ in forecasts), 3),
            "pointMAE": round(statistics.mean(abs(f["point"][h] - y) for f, y, _ in forecasts), 3),
            "seasonalNaiveMAE": round(statistics.mean(abs(naive-y) for _, y, naive in forecasts), 3)})
    return by_horizon


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--launcher", type=Path, required=True)
    parser.add_argument("--daemon", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--series-per-regime", type=int, default=96)
    parser.add_argument("--first-seed", type=int, default=321891)
    args = parser.parse_args()
    cohorts = {}
    with tempfile.TemporaryDirectory(prefix="forecaster-heldout-", dir="/private/tmp") as temp:
        root = Path(temp)
        profile = root / "profile"
        profile.mkdir()
        proc, log, base, token, _ = shared["start_daemon"](args.launcher, profile, root, shared["port"](), "http://127.0.0.1:9")
        try:
            db_path = profile / "spectral/permagent.db"
            now = dt.datetime.now(dt.timezone.utc)
            for index, regime in enumerate(REGIMES):
                samples = []
                api_times = []
                for offset in range(0, args.series_per_regime, 16):
                    project = root / f"{regime}-{offset}"
                    project.mkdir()
                    status, row = shared["request"](base, "/api/projects", token, "POST", {
                        "name": project.name, "slug": project.name.replace("_", "-"), "rootPath": str(project)})
                    assert status == 201, row
                    heldout = {}
                    with sqlite3.connect(db_path, timeout=30) as db:
                        for i in range(offset, min(offset+16, args.series_per_regime)):
                            sid = str(uuid.uuid4())
                            seed = args.first_seed + 10_000*index + i
                            values = generate(regime, seed)
                            heldout[sid] = {"seed": seed, "future": values[210:], "naive": values[203:210]}
                            db.execute("""INSERT INTO forecaster_series
                              (id, project_id, source_kind, subject, cadence, label, status, last_collected_at, created_at)
                              VALUES (?, ?, 'npm', ?, 'daily', ?, 'active', ?, ?)""",
                                       (sid, row["id"], f"synthetic-{i}", f"Synthetic {regime} {i}", now.isoformat(), now.isoformat()))
                            db.executemany("INSERT INTO forecaster_points (series_id, ts, value) VALUES (?, ?, ?)",
                                ((sid, (now.date()-dt.timedelta(days=209-j)).isoformat(), value)
                                 for j, value in enumerate(values[:210])))
                    began = time.monotonic()
                    status, market = shared["request"](base, f'/api/projects/{row["id"]}/market', token, timeout=120)
                    api_times.append(round(time.monotonic() - began, 3))
                    assert status == 200 and len(market["rows"]) == len(heldout), market
                    for row in market["rows"]:
                        forecast = row["forecast"]
                        assert forecast and forecast["horizon"] >= 7, row["refusal"]
                        item = heldout.pop(forecast["seriesId"])
                        item["forecast"] = forecast
                        samples.append(item)
                ets = [row for row in samples if row["forecast"]["method"] == "ets"]
                cohorts[regime] = {"series": len(samples), "etsSelected": len(ets), "allMethods": score(samples),
                                   "marketApiSecondsPerBatch": api_times, "batchSize": 16,
                                   "etsOnly": score(ets)}
        finally:
            shared["stop"](proc, log)
    args.output.write_text(json.dumps({"candidateDaemonSha256": shared["sha"](args.daemon),
        "method": "Fixed deterministic seed per independent series; only 210 daily observations enter the database; seven later draws remain in the test process.",
        "regimes": "Weekly sinusoid plus fixed positive drift and Gaussian measurement noise; local_level adds independent Gaussian level innovations.",
        "notes": "Each per-horizon Wilson interval uses independent series. Horizons within a series are correlated. No external market series or remote model.",
        "firstSeed": args.first_seed, "nominalCoverage": 0.8, "cohorts": cohorts}, indent=2)+"\n")


if __name__ == "__main__":
    main()
