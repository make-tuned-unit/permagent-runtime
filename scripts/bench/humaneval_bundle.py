#!/usr/bin/env python3
"""Build a self-contained, deterministic local evidence archive. Never uploads it."""
import argparse
from html import escape
import json
from pathlib import Path
import re
import zipfile

if __package__:
    from . import humaneval_score as score
    from . import humaneval_upstream as upstream
else:
    import humaneval_score as score
    import humaneval_upstream as upstream

ROOT = Path(__file__).resolve().parents[2]
LICENSE_SHA = "bcba3de214851cce46ed5af42d6698044616eeace887c3231bc7a20474ab639e"
EVIDENCE = ("answers.jsonl", "manifest.json", "samples.jsonl", "verdicts.jsonl", "summary.json", "crosscheck.json")
MODULES = ("humaneval_run", "humaneval_grade", "humaneval_score", "humaneval_upstream")
PRIVATE = re.compile(r"(/Users/|/private/|/var/folders/|/tmp/|\.local\b|<info-msg>|BEGIN .*PRIVATE KEY)", re.I)


def verified_files(root, folder):
    dataset = root / "HumanEval.jsonl.gz"
    tasks = score.load_tasks(dataset)
    manifest, rows = score.load_run(folder, tasks)
    files = {name: (folder / name).read_bytes() for name in EVIDENCE}
    summary = json.loads(files["summary.json"])
    check = json.loads(files["crosscheck.json"])
    if any(PRIVATE.search(row["answer"]) for row in rows):
        raise ValueError("Check possible private host details before packaging")
    if any(summary["files"][f] != score.sha(files[f]) for f in EVIDENCE[:4]):
        raise ValueError("Changed evidence")
    verdicts = [json.loads(line) for line in files["verdicts.jsonl"].splitlines()]
    if ([v["task_id"] for v in verdicts] != manifest["task_ids"]
            or any(summary[k] != v for k, v in score.summarize(rows, verdicts).items())
            or summary["scorer_sha256"] != score.sha((score.HERE / "humaneval_score.py").read_bytes())
            or summary["grader_sha256"] != score.sha((score.HERE / "humaneval_grade.py").read_bytes())
            or check["openai_human_eval_commit"] != upstream.REV
            or check["source_sha256"] != upstream.DIGESTS
            or check["samples_sha256"] != summary["files"]["samples.jsonl"]
            or check["matching_verdicts"] != len(tasks) or check["pass_at_1"] != summary["pass_at_1"]):
        raise ValueError("Reproduce both scorers before packaging")
    tree = {"evidence/" + name: data for name, data in files.items()}
    tree["HumanEval.jsonl.gz"] = dataset.read_bytes()
    tree["LICENSE"] = (ROOT / "LICENSE").read_bytes()
    tree["PROTOCOL.md"] = (ROOT / "docs/benchmarks/HUMANEVAL_PROTOCOL.md").read_bytes()
    tree["README.md"] = (ROOT / "docs/benchmarks/HUMANEVAL_REPLAY.md").read_bytes()
    for name in MODULES:
        tree[name + ".py"] = (score.HERE / (name + ".py")).read_bytes()
    for path, digest in [("LICENSE", LICENSE_SHA)] + [
        (f"human_eval/{module}.py", digest) for module, digest in upstream.DIGESTS.items()
    ]:
        data = (root / "openai" / path).read_bytes()
        if score.sha(data) != digest:
            raise ValueError(f"Upstream file changed: {path}")
        tree["openai/" + path] = data
    tree["index.html"] = render(manifest, summary, rows, verdicts, tasks).encode()
    return tree


def render(manifest, summary, rows, verdicts, tasks):
    total = summary["tasks"]
    model = escape(manifest["model"])
    version = escape(manifest["cli_version"])
    ins, outs = (summary["observed_tokens"][k] for k in ("input_tokens", "output_tokens"))
    cells, details = [], []
    for i, (row, verdict, task) in enumerate(zip(rows, verdicts, tasks)):
        name = escape(task["entry_point"])
        passed = verdict["passed"]
        outcome = escape(verdict["result"])
        state = "pass" if passed else "fail"
        label = f"{i:03} {name} · {outcome}"
        cells.append(f'<a href="#t{i}" class="{state}" title="{label}" aria-label="{label}">{i:03}</a>')
        calls = row.get("calls", [])
        tok = sum(c["input_tokens"] + c["output_tokens"] for c in calls) if calls else None
        usage = f"{tok:,} tokens" if tok else "No token count"
        details.append(f'<details id="t{i}"><summary><b class="{state}">{outcome}</b> '
                       f'<code>{i:03} / {name}</code> <small>{usage}</small></summary>'
                       f'<h3>Task</h3><pre>{escape(task["prompt"])}</pre>'
                       f'<h3>Original response</h3><pre>{escape(row["answer"])}</pre>'
                       '<a href="#grid">Back to all tasks ↑</a></details>')
    api = summary["local_api_usd"]
    per = summary["observed_tokens_per_solve"]
    cost = f"${api:.2f}" if api is not None else "Unknown"
    tokens = f"{per:,.0f}" if per else "Unknown"
    return f"""<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'">
<title>Permagent · HumanEval results</title>
<style>
*{{box-sizing:border-box}}html{{background:#f6f6f0;color:#14312c;font:16px/1.5 system-ui}}
body{{max-width:1000px;padding:3vw;margin:auto}}header,footer{{display:flex;flex-wrap:wrap;justify-content:space-between;
padding:16px 0;border-bottom:1px solid #b4c6be}}header strong{{letter-spacing:.09em}}h1{{font-size:clamp(34px,7vw,70px);
line-height:1.04;letter-spacing:-.05em;margin:44px 0 12px}}h2{{margin:40px 0 10px}}h3{{font-size:15px}}
p{{max-width:78ch}}a{{color:#145f51}}.score{{font-size:clamp(44px,9vw,94px);font-weight:650;letter-spacing:-.045em}}
.metrics{{display:grid;grid-template-columns:repeat(auto-fit,minmax(145px,1fr));gap:10px;border-top:1px solid #b4c6be;
border-bottom:1px solid #b4c6be;padding:20px 0}}.metrics strong{{display:block;font-size:26px}}
.grid{{display:grid;grid-template-columns:repeat(auto-fit,minmax(37px,1fr));gap:4px}}
.grid a,b{{font:600 12px/2.4 monospace;text-align:center;border-radius:4px;text-decoration:none}}
.pass{{background:#146255;color:white}}.fail{{background:#ffd7bd;color:#822e05}}
a:focus,.grid a:hover,details:target{{outline:3px solid #173b71;outline-offset:1px}}details{{padding:12px 6px;
border-top:1px solid #c4cfc7;scroll-margin:3em}}b{{display:inline-block;padding:0 6px}}
summary{{cursor:pointer}}small{{float:right}}pre{{background:#112b28;color:#dcf4e8;padding:16px;white-space:pre-wrap;
overflow-wrap:anywhere}}code{{overflow-wrap:anywhere}}footer{{margin-top:30px}}@media(max-width:650px){{small{{display:block;float:none}}}}
</style>
<header><strong>PERMAGENT / EVIDENCE</strong><span>Local evaluation · CLI {version}</span></header>
<h1>HumanEval · Python</h1><p>{model} via Ollama · One generation per task · Temperature 0</p>
<span class="score">{summary['pass_at_1']:.1%}</span> &nbsp; pass@1 · {summary['solved']} of {total} tasks
<div class="metrics"><div><strong>{ins:,}</strong>Input tokens</div><div><strong>{outs:,}</strong>Output tokens</div>
<div><strong>{tokens}</strong>Tokens per solve</div><div><strong>{cost}</strong>Local API charges</div></div>
<p>Failures count toward the totals. Local API charges exclude hardware, time and energy.
This single-function recipe tests Python generation. It does not exercise repository editing or multi-model routing.</p>
<h2 id="grid">All {total} tasks</h2>
<p><b class="pass">Passed</b> {summary['solved']} &nbsp; <b class="fail">Failed</b> {total-summary['solved']}
 &nbsp; Operational failures {summary['operational_failures']}. Select a number, then expand its row.</p>
<div class="grid">{''.join(cells)}</div>
<h2>Verification</h2><p>The local grader and OpenAI's aggregation code agreed on every verdict.
Both used the same sandboxed execution adapter. This is a self-run historical benchmark.
The replay checks reproducibility of the saved answers. It cannot authenticate their origin.</p>
<p><a href="README.md">Replay instructions</a> · <a href="evidence/summary.json">Results</a> ·
<a href="evidence/manifest.json">Run manifest</a> · <a href="SHA256SUMS">Checksums</a></p>
<h2>Inspect responses</h2>{''.join(details)}
<footer><span>Permagent · Local evidence</span><a href="#grid">Back to all tasks ↑</a></footer></html>"""


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--root", type=Path, required=True)
    p.add_argument("--evidence", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True, help="new .zip path")
    args = p.parse_args()
    files = verified_files(args.root, args.evidence)
    files["SHA256SUMS"] = "".join(f"{score.sha(data)}  {name}\n" for name, data in sorted(files.items())).encode()
    with zipfile.ZipFile(args.out, mode="x") as archive:
        for name, data in sorted(files.items()):
            info = zipfile.ZipInfo("permagent-humaneval/" + name)
            info.external_attr = 0o100644 << 16
            archive.writestr(info, data, compress_type=zipfile.ZIP_DEFLATED)
    print(score.sha(args.out.read_bytes()), args.out)


if __name__ == "__main__":
    main()
