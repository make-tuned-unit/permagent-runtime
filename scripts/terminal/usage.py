#!/usr/bin/env python3
"""Summarize the local Permagent cost ledger without reading conversations or credentials."""
import argparse
from contextlib import closing
import datetime as dt
import json
import os
from pathlib import Path
import sqlite3


# Goal-linked work includes non-coding goals. Keep it separate from recipe
# sessions and their children, even when both filters match the same call.
QUERY = """
WITH RECURSIVE coding(id) AS (
    SELECT id FROM sessions
    WHERE CASE WHEN json_valid(recipe_json)
               THEN json_extract(recipe_json, '$.title') = 'Permagent Coding Harness' END
    UNION
    SELECT s.id FROM sessions s JOIN coding c ON c.id = s.parent_session_id
),
calls AS (
    SELECT CASE WHEN goal_id IS NOT NULL THEN 'goal'
                WHEN session_id IN coding OR parent_session_id IN coding THEN 'coding'
                ELSE 'other' END AS scope,
        CASE WHEN :by_model THEN provider END AS route_provider,
        CASE WHEN :by_model THEN model END AS route_model,
        CASE WHEN call_purpose IN ('planning','user_response','tool_continuation','verification',
                                   'context_maintenance') THEN call_purpose ELSE 'other' END AS purpose,
        input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
        cost_usd, cache_write_cost, cache_read_cost, is_estimated,
        CASE WHEN session_id IS NOT NULL AND provider = 'anthropic' AND model IS NOT NULL THEN
            round(86400 * (julianday(ts) - lag(julianday(ts)) OVER
                (PARTITION BY session_id,provider,model ORDER BY julianday(ts),call_id)), 3)
        END AS followup_seconds,
        CASE WHEN json_valid(timing_json)
             THEN json_extract(timing_json,'$.cache_break.reason') END AS reason
    FROM cost_ledger WHERE julianday(ts) >= julianday(:start) AND julianday(ts) < julianday(:end)
)
SELECT scope, reason, purpose, route_provider, route_model, count(*), sum(input_tokens), sum(output_tokens),
       sum(cache_read_tokens), sum(cache_write_tokens), sum(cost_usd),
       sum(cache_write_cost), sum(cache_read_cost), sum(is_estimated),
       sum(CASE WHEN input_tokens IS NULL OR cache_read_tokens IS NULL OR cache_write_tokens IS NULL
                 OR input_tokens < cache_read_tokens + cache_write_tokens
                 OR cache_read_tokens < 0 OR cache_write_tokens < 0 THEN 1 ELSE 0 END),
       count(followup_seconds), sum(followup_seconds > 300 AND followup_seconds <= 3600)
FROM calls GROUP BY scope, reason, purpose, route_provider, route_model
"""

FIELDS = ("calls", "input_tokens", "output_tokens", "cache_reads", "cache_writes",
          "cost_usd", "write_usd", "read_usd", "estimated_calls", "invalid_cache_counts",
          "anthropic_followups", "anthropic_gaps_5m_to_1h")
REASONS = {"first_call", "prefix_intact", "tools_changed", "system_changed",
           "history_edited", "mask_boundary", "model_changed"}


def summarize(path, days, until, by_model=False):
    start = until - dt.timedelta(days=days)
    report = {"from": start.isoformat(), "until": until.isoformat(), "scopes": {}}
    with closing(sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True, timeout=2)) as db:
        db.execute("PRAGMA query_only=ON")
        params = {"start": report["from"], "end": report["until"], "by_model": by_model}
        routes = {}
        for scope, reason, purpose, provider, model, *values in db.execute(QUERY, params):
            row = report["scopes"].setdefault(scope, dict.fromkeys(FIELDS, 0))
            group = row.setdefault("purposes", {}).setdefault(purpose, dict.fromkeys(FIELDS, 0))
            if by_model:
                key = (scope, provider, model)
                if key not in routes:
                    route = dict.fromkeys(FIELDS, 0)
                    route.update(provider=provider, model=model)
                    routes[key] = route
                    row.setdefault("models", []).append(route)
            for field, value in zip(FIELDS, values):
                row[field] += value or 0
                group[field] += value or 0
                if by_model:
                    routes[key][field] += value or 0
            label = reason if reason in REASONS else ("other" if reason else "unreported")
            bucket = row.setdefault("prefix", {}).setdefault(label, {"calls": 0, "write_usd": 0})
            bucket["calls"] += values[0]
            bucket["write_usd"] += values[FIELDS.index("write_usd")] or 0
    for row in report["scopes"].values():
        if by_model:
            row["models"].sort(key=lambda item: -item["cost_usd"])
        row["read_fraction"] = (row["cache_reads"] / row["input_tokens"]
                                if row["input_tokens"] and not row["invalid_cache_counts"] else None)
        row["write_cost_fraction"] = row["write_usd"] / row["cost_usd"] if row["cost_usd"] else None
    return report


def count_label(count):
    return f"{count:,} call" if count == 1 else f"{count:,} calls"


def render(report):
    print("Permagent  /  Recorded usage in UTC")
    print(report["from"], "to", report["until"])
    if not report["scopes"]:
        print("No calls recorded in this window.")
        return
    print("Cache reads are included in input. Costs are ledger estimates in USD.")
    for scope, title in (("coding", "Coding recipe and children"), ("goal", "Goal-linked calls"),
                         ("other", "Other activity")):
        row = report["scopes"].get(scope)
        if not row:
            continue
        fraction = row["read_fraction"]
        pct = f"{fraction:.1%}" if fraction is not None else "unavailable"
        print(f"\n{title}  ·  {count_label(row['calls'])}  ·  ${row['cost_usd']:.3f}")
        print(f"  {row['input_tokens']:,} in  /  {row['output_tokens']:,} out  /  {pct} of input read from cache")
        print(f"  Cache reads ${row['read_usd']:.3f}  /  writes ${row['write_usd']:.3f}"
              f"  /  {row['estimated_calls']} calls flagged as estimated")
        if row["anthropic_followups"]:
            print(f"  Anthropic follow-ups after >5 to 60 min  "
                  f"{row['anthropic_gaps_5m_to_1h']} of {row['anthropic_followups']}")
        print("  By cache status")
        for reason, stats in sorted(row["prefix"].items(), key=lambda item: -item[1]["write_usd"]):
            print(f"    {reason:<20} {count_label(stats['calls']):>11}   ${stats['write_usd']:.3f} in writes")
        print("  By purpose")
        for purpose, stats in sorted(row["purposes"].items(), key=lambda item: -item[1]["cost_usd"]):
            fresh = stats["input_tokens"] - stats["cache_reads"]
            new = f"{fresh:,}" if not stats["invalid_cache_counts"] else "unavailable"
            print(f"    {purpose:<20} {count_label(stats['calls']):>11}   ${stats['cost_usd']:.3f}"
                  f"   {new} uncached in   {stats['output_tokens']:,} out")
        if "models" in row:
            print("  By model")
        for item in row.get("models", []):
            name = f"{item['provider'] or '?'}/{item['model'] or '?'}"
            safe = "".join(c if c.isprintable() else "?" for c in name)
            print(f"    {safe:<36} {count_label(item['calls']):>11}   ${item['cost_usd']:.3f}"
                  f"   {item['output_tokens']:,} out")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    default = Path(os.getenv("PERMAGENT_PATH_ROOT") or Path.home() / ".permagent") / "spectral" / "permagent.db"
    parser.add_argument("--database", type=Path, default=default)
    parser.add_argument("--days", type=int, default=30)
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--by-model", action="store_true", help="include provider and model names with totals")
    args = parser.parse_args()
    if not 1 <= args.days <= 36500:
        parser.error("--days must be between 1 and 36500")
    try:
        report = summarize(args.database, args.days, dt.datetime.now(dt.timezone.utc), args.by_model)
    except (sqlite3.Error, OSError) as error:
        parser.exit(1, f"Cannot read the Permagent ledger. Check --database. {error}\n")
    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    else:
        render(report)


if __name__ == "__main__":
    main()
