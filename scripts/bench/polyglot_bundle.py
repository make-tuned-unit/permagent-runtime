#!/usr/bin/env python3
"""Make a self-contained review page and offline replay ZIP from verified results."""
import argparse
import html
import json
from pathlib import Path
import re
import zipfile

if __package__:
    from . import polyglot_score as score
    from . import polyglot_receipts as receipts
else:
    import polyglot_score as score
    import polyglot_receipts as receipts

ROOT = Path(__file__).resolve().parents[2]
PRACTICE = "python/exercises/practice"
INDEX = score.pair.FIXTURE
PRIVATE = re.compile(r"/Users/|/private/|/var/folders/|/tmp/|<info-msg>|BEGIN .*PRIVATE KEY", re.I)
STYLES = """
*{box-sizing:border-box} body{margin:0;background:#f6f5ef;color:#162622;font:16px/1.55 system-ui}
main,header{max-width:1080px;margin:auto;padding:0 4vw}header,footer{display:flex;align-items:center;
justify-content:space-between;gap:20px;flex-wrap:wrap;border-bottom:1px solid #cccfc6;padding-block:20px}
header b{letter-spacing:.16em;font-size:13px}h1{font-size:clamp(34px,5.4vw,64px);line-height:1.02;
letter-spacing:-.045em;margin:48px 0 20px}h2{margin:40px 0 12px;letter-spacing:-.035em}p{max-width:80ch}
a{color:#175b54}code,pre{font:13px/1.55 ui-monospace,monospace;white-space:pre-wrap;overflow-wrap:anywhere}
.row,.compare{display:grid;grid-template-columns:1fr 1fr;gap:16px}
.card{background:#e4e7df;padding:clamp(12px,3vw,30px);border-radius:14px}
.compact{background:#063f38;color:#fafdf1}.number{font-weight:630;letter-spacing:-.06em;font-size:clamp(28px,5vw,54px)}
.label{font-size:13px;letter-spacing:.07em;text-transform:uppercase;font-weight:700}
dl{display:grid;grid-template-columns:1fr auto;gap:6px;font-size:14px}dd{margin:0;font-variant-numeric:tabular-nums}
.bar{background:#98ac9f55;height:9px;margin:12px 0 20px;border-radius:4px;overflow:hidden}
.bar i{display:block;height:100%;background:#327c67}.compact .bar i{background:#beeb82}
small{font-size:14px}details{padding:10px 0;border-top:1px solid #d0d3c9}summary{cursor:pointer}
summary>span,.columns{display:inline-grid;grid-template-columns:1.3fr 1fr 1fr;width:95%;align-items:center;
font-size:14px;gap:5px;font-variant-numeric:tabular-nums}summary>span>strong{overflow-wrap:anywhere}
.columns{font-weight:700;padding-left:18px;margin:8px 0}em{display:inline-block;min-width:46px;font-style:normal;
font-size:12px;font-weight:650;text-align:center;border-radius:5px;padding:3px;background:#fbdfc6;color:#822e05}
.pass{background:#c7eadb;color:#084d35}pre{background:#112924;color:#f2f5ea;padding:16px;border-radius:7px}
footer{border-top:1px solid #bcc5bd;margin-top:48px;padding-bottom:40px}
@media(max-width:650px){.row,.compare{grid-template-columns:1fr}.columns,summary>span{font-size:12px;width:92%}
summary>span small{display:block;font-size:12px}summary>span{vertical-align:middle}}
"""


def number(value):
    return "Unknown" if value is None else f"{value:,.0f}"


def render(report, rows, answers, repair_html=""):
    paired = report["paired"]
    metric = "tokens_per_solve" if min(report[p]["solved"] for p in ("full", "compact")) else "tokens"
    description = "tokens per solve" if metric == "tokens_per_solve" else "tokens used on all attempts"
    ceiling = max(1, *(report[p][metric] or 0 for p in ("full", "compact")))

    def card(profile):
        r = report[profile]
        metrics = {"Solved on first attempt": f"{r['solved']} / 34", "Input tokens": number(r["input_tokens"]),
                   "Output tokens": number(r["output_tokens"]), "All tokens": number(r["tokens"])}
        cells = "".join(f"<dt>{name}</dt><dd>{value}</dd>" for name, value in metrics.items())
        width = 100 * (r[metric] or 0) / ceiling
        return f"""<section class="card {profile}"><div class="label">{profile} system prompt</div>
            <div class="number">{number(r[metric])}</div>{description}
            <div class="bar"><i style="width:{width:.3f}%"></i></div><dl>{cells}</dl></section>"""

    def status(row):
        style, text = ("pass", "Pass") if row["passed"] else ("fail", "Fail")
        tokens = row["input_tokens"]
        total = number(tokens + row["output_tokens"]) if None not in (tokens, row["output_tokens"]) else "Unknown"
        return f'<span><em class="{style}">{text}</em> <small>{total}</small></span>'

    def detail(row, answer):
        label = html.escape(row["result"])
        return f"""<div><b>{row['profile'].title()}</b> · {label} · {row['tests']}/{row['expected']} tests ran
                   <pre>{html.escape(answer)}</pre></div>"""

    note = ("<p><strong>No complete solves.</strong> Tokens per solve are undefined. "
            "Lower token use alone cannot establish a more effective workflow.</p>"
            if not (report["full"]["solved"] or report["compact"]["solved"]) else "")
    table = {}
    for row, answer in zip(rows, answers):
        table.setdefault(row["task"], {})[row["profile"]] = (row, answer.get("answer", ""))
    listing = []
    for name, pair in sorted(table.items()):
        a, b = pair["full"], pair["compact"]
        listing.append(f"""<details><summary><span><strong>{html.escape(name)}</strong>{status(a[0])}
        {status(b[0])}</span></summary><div class="compare">{detail(*a)}{detail(*b)}</div></details>""")
    ci = paired["paired_bootstrap_95_tokens_per_solve"]
    interval = f"{ci[0]:+,.0f} to {ci[1]:+,.0f}" if ci is not None else "unavailable"
    jump = '<p><a href="#repairs">See the repair experiment ↓</a></p>' if repair_html else ""
    return f"""<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none';style-src 'unsafe-inline';base-uri 'none'">
<title>Permagent · Python editing experiment</title><style>{STYLES}</style>
<header><b>PERMAGENT / EVIDENCE</b><small>Local study · Aider Polyglot Python</small></header>
<main><h1>How much context does<br>one file need?</h1>
<p>34 Python exercises · 68 proposals · Qwen2.5-Coder 7B on Ollama. Both profiles saw the same instructions and starter
files. Each got one attempt per task without tests, example answers or feedback. Failed attempts count in the totals.</p>
<div class="row">{card("full")}{card("compact")}</div>{note}
{jump}<h2>Where the outcomes differ</h2>
<p>Both solved <b>{paired['both_solved']}</b>. Only full solved <b>{paired['full_only_solved']}</b>,
only compact solved <b>{paired['compact_only_solved']}</b>, and neither solved <b>{paired['neither_solved']}</b>.
The paired 95% bootstrap interval for the difference in tokens per solve (compact minus full) is
<b>{interval}</b>. This describes uncertainty across these tasks. A single run cannot measure model variability.</p>
<p>Local inference has hardware and energy costs. The experiment measures the proposal helper on one language.
It does not establish leaderboard position, autonomous repository performance or live router savings.</p>
<h2>Review every attempt</h2><p>Expand an exercise to inspect both original responses. Totals include input and output.</p>
<div class="columns"><span>Exercise</span><span>Full · tokens</span><span>Compact · tokens</span></div>
{''.join(listing)}
{repair_html}
<footer><a href="README.md">Replay instructions</a><a href="evidence/summary.json">Statistics</a>
<a href="evidence/manifest.json">Run identity</a><a href="SHA256SUMS">Checksums</a></footer></main></html>"""


def render_repair(data):
    report = json.loads(data["summary.json"])
    cards = []
    attempts = list(zip(map(json.loads, data["answers.jsonl"].splitlines()),
                        map(json.loads, data["verdicts.jsonl"].splitlines())))
    repeats = receipts.repeated_sources(attempts)
    for a, v in attempts:
        answer, feedback = a.get("answer", ""), a["feedback"]
        score.require(not PRIVATE.search(answer + feedback), "Review private diagnostic markers")
        state, result = ("pass", "Pass") if v["passed"] else ("fail", "Fail")
        counts = v["input_tokens"], v["output_tokens"]
        tokens = number(sum(counts)) if None not in counts else "Unknown"
        tag = " · identical code" if v["task"] in repeats["repeated_tasks"] else ""
        cards.append(f"""<details><summary><em class="{state}">{result}</em> {html.escape(v['task'])}
            <small> · {tokens} repair tokens{tag}</small></summary>
            <p>{html.escape(v["result"])} · {v["tests"]}/{v["expected"]} tests ran</p>
            <div class="compare"><div><b>Feedback sent</b><pre>{html.escape(feedback)}</pre></div>
            <div><b>Second response</b><pre>{html.escape(answer)}</pre></div></div></details>""")
    per_solve = (f"{number(report['tokens_per_solve'])} tokens per solve" if report['solved']
                 else "tokens per solve undefined")
    return f"""<h2 id="repairs">Follow-up · one repair with test feedback</h2>
        <p>After the initial results, we tried a second turn on all 34 compact proposals.
        This follow-up uses the same model with the original code, request and failure diagnostics.
        Tokens include both compact rounds and all failed calls. The full profile received no repair turn.</p>
        <section class="card compact"><div class="label">Solved after repair</div>
        <div class="number">{report['solved']} / 34</div>{number(report['tokens'])} total tokens ·
        {per_solve}</section>
        <p><strong>{len(repeats['repeated_tasks'])} repairs repeated the original code byte for byte.</strong>
        Those second calls consumed {number(repeats['repeated_tokens'])} tokens, included in the total above.</p>
        <p><a href="repair/summary.json">Follow-up statistics</a> · Expand each exercise to inspect feedback and output.</p>
        {''.join(cards)}"""


def supplement(tree, suite, evidence, repair):
    if __package__:
        from . import polyglot_repair_score as repair_score
    else:
        import polyglot_repair_score as repair_score
    data = repair_score.evaluate(suite / PRACTICE, evidence, repair, replay=True)
    for name, blob in data.items():
        score.require((repair / name).read_bytes() == blob, f"Repair replay changed {name}")
        tree["repair/" + name] = blob
    for module in ("polyglot_feedback", "polyglot_repair", "polyglot_repair_score"):
        path = f"scripts/bench/{module}.py"
        tree[path] = (ROOT / path).read_bytes()
    protocol = "docs/benchmarks/POLYGLOT_REPAIR_PROTOCOL.md"
    tree[protocol] = (ROOT / protocol).read_bytes()
    return render_repair(data)


def files(suite, evidence, repair=None):
    verified = score.score(suite / PRACTICE, evidence, replay=True)
    for name, data in verified.items():
        score.require((evidence / name).read_bytes() == data, f"Replay changed {name}")
    answers = list(map(json.loads, verified["answers.jsonl"].splitlines()))
    score.require(not any(PRIVATE.search(a.get("answer", "")) for a in answers), "Review private data markers")
    verdicts = list(map(json.loads, verified["verdicts.jsonl"].splitlines()))
    tree = {"evidence/" + name: blob for name, blob in verified.items()}
    for rel in ("LICENSE", "scripts/terminal/propose.py", "scripts/bench/fixtures/polyglot-python.json",
                "docs/benchmarks/POLYGLOT_PAIR_PROTOCOL.md"):
        tree[rel] = (ROOT / rel).read_bytes()
    for name in ("polyglot_pair", "polyglot_score", "polyglot_grade", "polyglot_stats",
                 "polyglot_receipts", "humaneval_grade"):
        rel = f"scripts/bench/{name}.py"
        tree[rel] = (ROOT / rel).read_bytes()
    tree["README.md"] = (ROOT / "docs/benchmarks/POLYGLOT_PAIR_REPLAY.md").read_bytes()
    for name, digest in {"README.md": "9a06b876910a1566e5152658213d70e62922642513c7dfeb04bed868d510856e",
                         "PYTHON-LICENSE": "e52f804e74f0fbd34e8927962319df346166b8194094309a0aee318693df44df"}.items():
        data = (suite / name).read_bytes()
        score.require(score.sha(data) == digest, f"Changed attribution {name}")
        tree["suite/" + name] = data
    for path in json.loads(INDEX.read_bytes())["files"]:
        tree[f"suite/{PRACTICE}/{path}"] = (suite / PRACTICE / path).read_bytes()
    extra = supplement(tree, suite, evidence, repair) if repair else ""
    tree["index.html"] = render(json.loads(verified["summary.json"]), verdicts, answers, extra).encode()
    tree["SHA256SUMS"] = "".join(f"{score.sha(blob)}  {name}\n" for name, blob in sorted(tree.items())).encode()
    return tree


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--repair", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    contents = files(args.suite, args.evidence, args.repair)
    with zipfile.ZipFile(args.out, "x") as z:
        for name, data in sorted(contents.items()):
            entry = zipfile.ZipInfo("permagent-python-pair/" + name)
            entry.external_attr = 0o100644 << 16
            z.writestr(entry, data, compress_type=zipfile.ZIP_DEFLATED)
    print(score.sha(args.out.read_bytes()), args.out.name, sep="  ")


if __name__ == "__main__":
    main()
