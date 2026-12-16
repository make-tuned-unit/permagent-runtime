#!/usr/bin/env python3
"""Build a self-contained offline review of the two repair configurations."""
import argparse
from html import escape
import json
from pathlib import Path
import zipfile

if __package__:
    from . import polyglot_bundle as base, polyglot_switch_score as scorer
else:
    import polyglot_bundle as base
    import polyglot_switch_score as scorer

number = base.number


def render(report, same, alternate):
    def card(mode, name):
        r = report[mode]
        cls = "compact" if mode == "alternate" else ""
        metrics = (("Repeated source", len(r["repeated_tasks"])), ("Operational errors", r["operational_errors"]),
                   ("Measured calls", f'{r["measured_calls"]} / 68'),
                   ("Measured tokens", number(r["measured_tokens"])), ("Total tokens", number(r["tokens"])),
                   ("Tokens per solve", number(r["tokens_per_solve"]) if r["solved"] else "Undefined"))
        items = "".join(f"<dt>{key}</dt><dd>{value}</dd>" for key, value in metrics)
        return f"""<section class="card {cls}"><div class="label">{name}</div>
            <div class="number">{r['solved']} / 34</div>complete solves<dl>{items}</dl></section>"""

    def status(v):
        if v["passed"]:
            return '<em class="pass">Pass</em>'
        return "<em>" + escape(v.get("operational_error") or "Fail") + "</em>"

    def detail(name, attempt):
        a, v = attempt
        text = a.get("answer") or "No model answer recorded."
        scorer.require(not base.PRIVATE.search(text), "Private marker in a response")
        outcome = v["result"]
        return f"""<div><b>{name}</b> · {escape(outcome)} · {v['tests']}/{v['expected']} tests ran
            <pre>{escape(text)}</pre></div>"""

    rows = []
    for (a, v), (b, w) in zip(same, alternate):
        scorer.require(a["task"] == b["task"] and a["prompt_sha256"] == b["prompt_sha256"],
                       "Different repair prompts")
        rows.append(f"""<details><summary><span><strong>{escape(a['task'])}</strong>
            <span>{status(v)}</span><span>{status(w)}</span></span></summary>
            <b>Shared feedback</b><pre>{escape(a['feedback'])}</pre>
            <div class="compare">{detail("Qwen", (a, v))}{detail("Gemma", (b, w))}</div></details>""")
    paired = report["paired"]
    return f"""<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none';style-src 'unsafe-inline';base-uri 'none'">
<title>Permagent · Repair comparison</title><style>{base.STYLES}</style>
<header><b>PERMAGENT / EVIDENCE</b><small>Aider Polyglot · Python track</small></header>
<main><h1>Does switching models<br>fix more failures?</h1>
<p>Qwen2.5-Coder 7B failed 34 first attempts. For each exercise we gave two local models
the same original request, proposed code and failure report. Each got one turn to repair it.
<a href="original.html">Review the first attempts</a>.</p>
<div class="row">{card('same', 'Retry · Qwen2.5-Coder 7B')}{card('alternate', 'Switch · Gemma 4 E4B QAT')}</div>
<p>Each workflow counts all 34 original calls and 34 repair attempts. Missing receipts leave
the total unknown. The models use different tokenizers and system templates.
All calls ran on local Ollama. Token counts alone do not measure energy, time or dollar savings.</p>
<h2>Paired outcomes</h2>
<p>Only Qwen solved {len(paired['same_only'])}. Only Gemma solved {len(paired['alternate_only'])}.
Both solved {paired['both']}. Neither solved {paired['neither']}.
The exact two-sided McNemar p-value is {paired['mcnemar_exact_two_sided_p']:.4g}.</p>
<p>We chose this comparison after seeing Qwen's results. These are development tasks, with
no automatic routing or leaderboard submission. Machine load varied during generation.</p>
<h2>Inspect the repairs</h2>
<div class="columns"><span>Exercise</span><span>Qwen</span><span>Gemma</span></div>
{''.join(rows)}
<footer><a href="README.md">Replay instructions</a><a href="alternate/summary.json">Statistics</a>
<a href="alternate/run.json">Run identity</a><a href="SHA256SUMS">Checksums</a></footer></main></html>"""


def files(suite, first, alternate):
    same = first / "repair"
    tree = base.files(suite, first, same)
    data = scorer.evaluate(suite / base.PRACTICE, first, alternate, replay=True)
    for name, blob in data.items():
        scorer.require((alternate / name).read_bytes() == blob, f"Changed alternate replay for {name}")
        tree["alternate/" + name] = blob
    for name in list(tree):
        if name.startswith("repair/"):
            tree["evidence/" + name] = tree.pop(name)
    tree["original.html"] = tree.pop("index.html").replace(b'href="repair/', b'href="evidence/repair/')
    for name in ("scripts/bench/polyglot_switch.py", "scripts/bench/polyglot_switch_score.py",
                 "docs/benchmarks/POLYGLOT_SWITCH_PROTOCOL.md"):
        tree[name] = (base.ROOT / name).read_bytes()
    def records(folder):
        return zip(scorer.read_rows(folder, "answers.jsonl"), scorer.read_rows(folder, "verdicts.jsonl"))
    tree["index.html"] = render(json.loads(data["summary.json"]), records(same), records(alternate)).encode()
    original = tree["README.md"].decode().replace("index.html", "original.html")
    original = original.replace("--repair repair", "--repair evidence/repair").replace(
        "--replay repair", "--replay evidence/repair")
    tree["README.md"] = ("""# Permagent · local model switch

Open `index.html` to compare the repairs. Use the instructions below for the original studies first.
The portable recount covers only the original and same-model runs. To regrade all alternate repairs
and compare the paired results on the supported Mac, run this from the extracted folder.

```sh
/usr/bin/python3 -B scripts/bench/polyglot_switch_score.py \\
  --practice suite/python/exercises/practice --first evidence --replay alternate
```

The alternate scorer reconstructs each user request and reuses the saved failure reports.
See `docs/benchmarks/POLYGLOT_SWITCH_PROTOCOL.md` for the analysis plan.

""" + original).encode()
    del tree["SHA256SUMS"]
    tree["SHA256SUMS"] = "".join(f"{base.score.sha(b)}  {n}\n" for n, b in sorted(tree.items())).encode()
    return tree


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("suite", "first", "alternate", "out"):
        p.add_argument("--" + name, type=Path, required=True)
    args = p.parse_args()
    tree = files(args.suite, args.first, args.alternate)
    with zipfile.ZipFile(args.out, "x") as archive:
        for name, data in sorted(tree.items()):
            entry = zipfile.ZipInfo("permagent-repair-study/" + name)
            entry.external_attr = 0o100644 << 16
            archive.writestr(entry, data, compress_type=zipfile.ZIP_DEFLATED)
    print(base.score.sha(args.out.read_bytes()), args.out.name, sep="  ")


if __name__ == "__main__":
    main()
