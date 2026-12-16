#!/usr/bin/env python3
"""Create a deterministic, offline HTML report with inputs and replay tools."""
import argparse
from html import escape
import json
from pathlib import Path
import zipfile

if __package__:
    from . import quixbugs_line_score as score
else:
    import quixbugs_line_score as score

import repair_local

ROOT = score.run.HERE.parents[1]
RESULTS = Path("scripts/bench/results/quixbugs-line-20261215")
FOLDER = ROOT / RESULTS


def report(summary, verdicts, original, answers, extra):
    def number(x):
        return f"{x:,.0f}" if x is not None else "Unknown"

    def card(key, title):
        r = summary[key]
        tiles = "".join(f'<i class="{"passed" if v["name"] in r["solved"] else ""}"></i>' for v in verdicts)
        return f"""<article class="{key}">{title}<h2>{r["count"]}<small> / 40</small></h2>
<div class="grid" aria-hidden="true">{tiles}</div><dl>
<dt>Model attempts</dt><dd>{r["attempts"]}</dd><dt>Total tokens</dt><dd>{number(r["tokens"])}</dd>
<dt>Tokens per solve</dt><dd>{number(r["tokens_per_solve"])}</dd></dl></article>"""

    def task(a, v, old):
        name = v["name"]
        calls = score.usage(a)
        route = "Model" if name in summary["simulated_routes"] else (
            "Incomplete" if name in summary["incomplete_baselines"] else "Offline")
        def mark(key):
            return '<b class="yes">Pass</b>' if name in summary[key]["solved"] else "—"
        tokens = number(sum(calls) if calls else None)
        response = escape(a.get("answer") or "No response")
        proposal = escape(v.get("patch", "No valid single-line replacement."))
        local = escape(old.get("patch", "No offline patch."))
        state = ("No baseline credit" if name in summary["incomplete_baselines"] else
                 "Passed twice" if name in summary["direct"]["solved"] else "No verified change")
        if name in extra:
            state += f" · {extra[name]['proposal_failures']} of {extra[name]['cases']:,} follow-up checks failed"
        return f"""<details><summary><span>{escape(name)}</span><span>{route}</span>
<span>{mark("direct")}</span><span>{mark("simulated")}</span></summary>
<section><p>{v["tests"]} cases · {tokens} model tokens · {state}</p>
<h4>Model response</h4><pre>{response}</pre><pre>{proposal}</pre>
<h4>Offline search · {len(old["attempts"])} edits</h4><pre>{local}</pre>
<a href="suite/python_programs/{name}.py">Source</a> ·
<a href="suite/python_testcases/test_{name}.py">Original tests</a> ·
<a href="suite/correct_python_programs/{name}.py">Reference</a></section></details>"""

    return f"""<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none';style-src 'unsafe-inline';base-uri 'none'">
<title>Permagent · Local repair comparison</title>
<style>
*{{box-sizing:border-box}}body{{background:#f4f4ee;color:#172e2b;font:16px/1.5 system-ui;margin:auto;
max-width:1100px;padding:36px 5vw 90px}}header,nav,.cards{{display:flex;align-items:center;gap:14px;
flex-wrap:wrap}}header{{justify-content:space-between;font:600 12px monospace;letter-spacing:.09em}}
h1{{font:500 clamp(36px,6vw,65px)/1.02 Georgia,serif;max-width:770px;letter-spacing:-.035em;margin:56px 0 20px}}
p{{max-width:77ch}}a,.yes{{color:#0e6959}}a{{text-underline-offset:3px}}nav{{margin:24px 0}}
.cards{{margin:28px 0}}article{{flex:1 0 218px;padding:24px;border-radius:14px;background:white;font-weight:600}}
.simulated{{background:#193c36;color:white}}h2{{font-size:42px;line-height:1;margin:16px 0}}
small{{font-size:20px;opacity:.68}}dl{{display:grid;grid-template-columns:1fr auto;gap:6px;margin-bottom:0;font-size:14px}}
dt{{font-weight:400}}dd{{margin:0;text-align:right;font-variant-numeric:tabular-nums}}
.grid{{display:grid;grid-template-columns:repeat(10,1fr);gap:4px;margin:22px 0}}
i{{height:9px;background:#89999340;border-radius:2px}}.passed{{background:#138371}}.simulated .passed{{background:#cbef92}}
summary,.labels{{display:grid;grid-template-columns:minmax(0,2fr) 1fr .75fr .75fr;align-items:center;gap:8px;padding:14px 5px}}
summary{{cursor:pointer;list-style:none;border-top:1px solid #ccd6cf;font-size:14px}}summary:hover{{background:#e7eee8}}
summary::-webkit-details-marker{{display:none}}summary span:first-child{{font:600 14px monospace;overflow-wrap:anywhere}}
summary span:first-child:before{{content:'+ '}}details[open] span:first-child:before{{content:'− '}}
.labels{{margin-top:28px;font-weight:600;font-size:13px}}section{{padding:20px;background:white}}
aside{{padding:10px 24px;border-left:4px solid #bd6030;background:#fcf0df}}pre{{padding:16px;background:#172e2b;color:#f5ffe0;border-radius:9px;overflow:auto}}
@media(max-width:560px){{summary,.labels{{grid-template-columns:1.5fr 1fr .7fr .8fr;font-size:11px;gap:4px}}
summary span:first-child{{font-size:12px}}}}
</style><header>PERMAGENT / BENCHMARKS <span>15 DEC 2026 · PYTHON</span></header>
<main><h1>When does a local model help repair a bug?</h1>
<p>We ran Qwen2.5-Coder 7B once on every Python program in QuixBugs. The model received numbered
source lines, including embedded examples. Separate tests and reference solutions stayed out of the prompt.</p>
<div class="cards">{card("offline","Offline search")}{card("direct","Model on every task")}{card("simulated","Search first · simulated")}</div>
<p>Each square represents one program in alphabetical order. A colored square marks a repair
that passed twice after a failing baseline. The simulation keeps five offline fixes and requests
a model suggestion on 29 failures. Six incomplete baselines get no credit and skip the fallback.</p>
<aside><h3>One test pass hid a regression</h3>
<p>The cycle detector returned None instead of False on 32 acyclic lists. The supplied tests accepted
both. The parentheses fix passed all 2,047 additional strings. We added a check for newly introduced
implicit returns after the study. Replaying the saved suggestions with this check leaves
<strong>6 of 40</strong> combined passes. This is a post-study estimate.</p>
<a href="{RESULTS}/extra.json">Inspect the additional checks</a></aside>
<p>These are token counts for one local deployment. They exclude CPU time and energy.
The simulation reuses recorded answers. Earlier failures were visible during development.
Passing these tests does not establish general correctness.</p>
<p>The original reference checks all passed. Two replays kept the same patches and score,
but the Levenshtein reference did not complete and one failed search returned a different failure count.
<a href="{RESULTS}/audit.json">Inspect the replay differences</a>.</p>
<nav><a href="README.txt">Reproduce offline</a><a href="docs/benchmarks/QUIXBUGS_LINE_PROTOCOL.md">Protocol</a>
<a href="{RESULTS}/summary.json">Summary</a><a href="{RESULTS}/answers.jsonl">Responses</a></nav>
<div class="labels"><span>Program</span><span>Route</span><span>Model</span><span>Combined</span></div>
{''.join(task(a,v,o) for a,v,o in zip(answers,verdicts,original))}</main></html>""".encode()


def collect(suite):
    index, _ = score.study.fixtures(suite)
    files = {"suite/" + k: score.study.read(suite, index, k).encode() for k in index["files"]}
    verdicts = (FOLDER / "verdicts.jsonl").read_bytes()
    summary = score.recount(FOLDER, verdicts)
    score.require(summary == json.loads((FOLDER / "summary.json").read_bytes()), "Different summary")
    original, answers, _ = score.inputs(FOLDER)
    extra = json.loads((FOLDER / "extra.json").read_bytes())
    outcomes = list(map(json.loads, verdicts.splitlines()))
    guard = {}
    for a, v in zip(answers, outcomes):
        name = v["name"]
        if name in summary["direct"]["solved"]:
            before = files[f"suite/python_programs/{name}.py"].decode()
            after = score.line.candidate(before, a["answer"])
            score.require(score.sha(after.encode()) == v["sha256"], "Candidate hash mismatch")
            guard[name] = repair_local.preserves_returns(before, after)
    score.require(guard == {"detect_cycle": False, "is_valid_parenthesization": True}
                  and summary["simulated"]["count"] == 7 and extra["detect_cycle"]["proposal_failures"] == 32
                  and extra["is_valid_parenthesization"]["proposal_failures"] == 0, "Different follow-up")
    files["index.html"] = report(summary, outcomes, original, answers, extra)
    for path in ["LICENSE", "docs/benchmarks/QUIXBUGS_PROTOCOL.md", "docs/benchmarks/QUIXBUGS_LINE_PROTOCOL.md",
                 "scripts/bench/fixtures/quixbugs-python.json", score.BASE.relative_to(ROOT),
                 *(RESULTS / f for f in ("summary.json", "manifest.json", "answers.jsonl", "verdicts.jsonl", "extra.json", "audit.json")),
                 *("scripts/terminal/" + name + ".py" for name in ("propose", "repair", "repair_line", "repair_local", "sandbox_python")),
                 *("scripts/bench/quixbugs" + suffix + ".py" for suffix in (
                     "", "_line_run", "_line_finish", "_line_score", "_line_checks", "_line_bundle"))]:
        files[str(path)] = (ROOT / path).read_bytes()
    files["README.txt"] = f"""Permagent / QuixBugs Python · December 15, 2026

Open index.html locally. The report needs no JavaScript, provider or network.
QuixBugs fixtures from https://github.com/jkoppel/QuixBugs at {index["commit"]}
are included with their license. See docs/benchmarks/QUIXBUGS_LINE_PROTOCOL.md.

Verify the archive, then recount the saved results without running candidate code.

shasum -a 256 -c SHA256SUMS
python3 -B scripts/bench/quixbugs_line_score.py --results {RESULTS} --recount

For full regrading on macOS with Apple Command Line Tools, inspect the scripts first
and use a disposable environment. Candidates and tests share an interpreter in the
sandbox. Resource limits can change a verdict. The strict replay reports any difference.

/usr/bin/python3 -B scripts/bench/quixbugs_line_score.py --results {RESULTS} --replay suite

Verify the additional behavioral checks written after observing the two accepted proposals.

/usr/bin/python3 -B scripts/bench/quixbugs_line_checks.py --suite suite --verify

This package includes the measured answers, their receipts, the previous offline search
records and both evaluation protocols. The simulated policy uses the frozen search
records. It does not rerun that search or call a model. The model generation scripts
are included for inspection. No weights, user credentials or executable are included.
""".encode()
    files["SHA256SUMS"] = "".join(f"{score.sha(raw)}  {p}\n" for p, raw in sorted(files.items())).encode()
    return files


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    data = collect(args.suite)
    with zipfile.ZipFile(args.out, "x") as bundle:
        for name, raw in sorted(data.items()):
            entry = zipfile.ZipInfo("permagent-line-study/" + name)
            entry.external_attr = 0o100644 << 16
            bundle.writestr(entry, raw, compress_type=zipfile.ZIP_DEFLATED)
    print(score.run.file_sha(args.out), args.out.name, sep="  ")
