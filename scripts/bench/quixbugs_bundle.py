#!/usr/bin/env python3
"""Package the pinned QuixBugs subset, repair records and a script-free review."""
import argparse
from html import escape
import json
from pathlib import Path
import zipfile

if __package__:
    from . import quixbugs as study
else:
    import quixbugs as study

require, sha = study.require, study.digest
ROOT = Path(__file__).resolve().parents[2]
RUN = Path("scripts/bench/results/quixbugs-python-20261215")
ENGINE = ["scripts/terminal/repair.py", "scripts/terminal/sandbox_python.py", "scripts/bench/quixbugs.py"]


def review(rows, report, cli, extra):
    def item(row):
        name = escape(row["name"])
        attempts = row["attempts"]
        status = "Passed" if row["passed"] else escape(row["state"]).capitalize()
        if not row["reference_passed"]:
            status = "Control failed"
        color = "ok" if row["passed"] else "missing" if "baseline_failures" not in row else ""
        baseline = row.get("baseline_failures")
        note = f'{baseline} of {row["tests"]} failed before repair' if baseline is not None else "Incomplete baseline"
        edits = "".join(f'<li>Line {a["line"]} · {escape(a["edit"])} · ' +
                        ("incomplete check" if a["failures"] is None else f'{a["failures"]} failing') +
                        '</li>' for a in attempts)
        diff = ''
        if "patch" in row:
            patch = escape(row["patch"])
            match = "Same syntax tree as reference" if row["exact_ast"] else "Different syntax tree from reference"
            diff = f"<pre>{patch}</pre><b>{match}</b>"
        return f"""<details class="{color}"><summary><span>{name}</span> <strong>{status}</strong>
<small>{len(attempts)} edits</small></summary><section>{note} ·
<a href="suite/python_programs/{name}.py">Original</a> ·
<a href="suite/python_testcases/test_{name}.py">Tests</a> ·
<a href="suite/correct_python_programs/{name}.py">Reference</a>{diff}
<ol>{edits}</ol></section></details>"""

    note = "".join(f' For {escape(r["name"])}, the study recorded {escape(r["expected"])} '
                   f'({r["expected_edits"]} edits). The CLI reported {escape(r["observed"])} '
                   f'({r["observed_edits"]} edits). ' for r in cli["mismatches"])
    total = sum(r["cases"] for r in extra.values())
    solved = len(report["solved"])
    same = len(report["reference_ast_matches"])
    ordered = sorted(rows, key=lambda r: (not r["passed"], r["state"] == "incomplete", r["name"]))
    return f"""<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none';style-src 'unsafe-inline';base-uri 'none'">
<title>Permagent · QuixBugs Python</title>
<style>
*{{box-sizing:border-box}}body{{margin:auto;padding:32px 5vw 80px;max-width:1060px;color:#153734;
background:#f6f7f3;font:16px/1.55 system-ui}}header,summary,nav{{display:flex;align-items:center;
justify-content:space-between;gap:12px;flex-wrap:wrap}}header{{letter-spacing:.12em;font-size:12px}}
h1{{font-size:clamp(36px,6vw,64px);line-height:1.05;letter-spacing:-.05em;margin:50px 0 18px}}
p{{max-width:77ch}}a{{color:#11685e;text-underline-offset:3px}}nav{{justify-content:start;
margin:32px 0}}article{{display:grid;grid-template-columns:repeat(auto-fit,minmax(145px,1fr));
border-radius:18px;padding:24px;background:#113e38;color:#d2e9df;gap:16px;margin:26px 0}}
article b{{display:block;color:#c8fa98;font-size:32px;line-height:1.25}}details{{border-bottom:1px solid #cbd8cf}}
summary{{cursor:pointer;padding:13px 4px;list-style:none}}summary::-webkit-details-marker{{display:none}}
summary:hover{{background:#eaf0eb}}summary:before{{content:'+';font-size:20px}}
details[open] summary:before{{content:'−'}}span{{flex:1;overflow-wrap:anywhere;font:600 15px monospace}}
strong,small{{font-size:13px}}strong{{font-weight:500;color:#526567}}small{{min-width:54px;text-align:right}}
.ok strong{{color:#126047;background:#d1f3de;padding:3px 12px;border-radius:20px}}
.missing strong{{color:#924b16}}section{{padding:14px;font-size:14px;background:white}}
pre{{padding:16px;overflow:auto;background:#173834;color:#f7ffdc;border-radius:8px}}
@media(max-width:550px){{span{{flex-basis:85%}}strong{{margin-left:24px}}}}
</style><header><b>PERMAGENT / REPAIR</b>PYTHON · QUIXBUGS</header>
<main><h1>What can one edit fix?</h1>
<p>Permagent ranked lines by coverage in passing and failing tests, then tried up to 12 edits per
program. A patch had to pass the adapted tests twice. All 40 programs count, including incomplete runs.</p>
<article><div><b>{solved} / 40</b>Passed twice</div><div><b>{same}</b>Reference matches</div>
<div><b>{report["attempts"]}</b>Edits tried</div><div><b>0</b>Model calls</div></article>
<p>{report["tests"]} visible cases · {len(report["incomplete"])} incomplete baselines ·
{40-len(report["control_errors"])}/40 reference controls passed · {cli["verified"]}/40 CLI results matched. The same five patches passed.{note}</p>
<p>A reference match means the same Python syntax tree. A passing patch can still fail on other inputs.
After the study, all five proposals passed {total:,} additional comparisons with arithmetic,
enumeration and standard library results. Each buggy original failed its follow-up suite.
<a href="{RUN}/extra.json">Inspect the extra checks</a>.</p>
<p>The repeat matched all 230 candidate hashes and all 40 verdicts. Three rejected edits returned
failure counts where the first run had none. The strict byte comparison failed.
<a href="{RUN}/audit.json">Inspect the differences</a>.</p>
<p>This local study measures single-file repair. It cannot rank models or demonstrate routing savings.</p>
<nav><a href="README.txt">Replay offline</a><a href="docs/benchmarks/QUIXBUGS_PROTOCOL.md">Protocol</a>
<a href="{RUN}/results.jsonl">Raw results</a><a href="{RUN}/cli.json">CLI receipt</a></nav>
<h2>Inspect each attempt</h2>{''.join(map(item, ordered))}</main></html>""".encode()


def collect(root):
    index, data = study.fixtures(root)
    files = {"suite/" + path: study.read(root, index, path).encode() for path in index["files"]}
    for path in [*ENGINE, "scripts/bench/fixtures/quixbugs-python.json", "LICENSE",
                 "docs/benchmarks/QUIXBUGS_PROTOCOL.md", "scripts/bench/quixbugs_bundle.py",
                 "scripts/bench/quixbugs_checks.py", "scripts/bench/compare_repair.py", "scripts/bench/quixbugs_cli.py"]:
        files[path] = (ROOT / path).read_bytes()
    for name in ["results.jsonl", "summary.json", "cli.json", "extra.json", "audit.json", "LICENSE"]:
        files[str(RUN / name)] = (ROOT / RUN / name).read_bytes()
    raw = files[str(RUN / "results.jsonl")]
    rows = list(map(json.loads, raw.splitlines()))
    report = json.loads(files[str(RUN / "summary.json")])
    cli = json.loads(files[str(RUN / "cli.json")])
    require(sha(raw) == report["results_sha256"] and report["revision"] == index["commit"], "Study changed")
    require(report["scripts"] == {Path(p).name: sha(files[p]) for p in ENGINE}, "Engine changed")
    require([r["name"] for r in rows] == list(data) and report["tasks"] == cli["checked"] == 40, "Coverage")
    require(cli["results_sha256"] == sha(raw) and cli["verified"] + len(cli["mismatches"]) == 40 and
            cli["matched_patches"] == report["solved"], "CLI record mismatch")
    require(report["solved"] == [r["name"] for r in rows if r["passed"]] and report["calls"] == 0, "Score")
    require(report["reference_ast_matches"] == [r["name"] for r in rows if r["passed"] and r["exact_ast"]],
            "Reference comparison")
    require(report["attempts"] == sum(len(r["attempts"]) for r in rows), "Edit count")
    audit = json.loads(files[str(RUN / "audit.json")])
    require(audit["original_sha256"] == sha(raw) and len(audit["rejected_edit_differences"]) == 3,
            "Different diagnostic")
    extra = json.loads(files[str(RUN / "extra.json")])
    require(list(extra) == report["solved"] and len(extra) == 5 and
            all(r["proposal"] == r["reference"] == "passed" and r["baseline"] == "failed"
                for r in extra.values()), "Different extra checks")
    files["index.html"] = review(rows, report, cli, extra)
    files["README.txt"] = f"""Permagent · offline QuixBugs Python review

Open index.html locally. The report uses no network resources or JavaScript.
QuixBugs fixtures from https://github.com/jkoppel/QuixBugs at {index["commit"]}
are included under suite/ with their license. See docs/benchmarks/QUIXBUGS_PROTOCOL.md.
The original pytest tests are adapted to unittest. Two upstream slow cases are skipped.

On macOS with Apple Command Line Tools, inspect the code first, then run from this folder.
Use a disposable environment. The sandboxed tests and candidate share a Python interpreter.
Resource limits can make individual outcomes sensitive to machine load.

shasum -a 256 -c SHA256SUMS
/usr/bin/python3 -B scripts/bench/quixbugs.py --suite suite --replay {RUN}

If the strict replay differs, save another run in a new folder and compare the records.

/usr/bin/python3 -B scripts/bench/quixbugs.py --suite suite --out repeat
/usr/bin/python3 -B scripts/bench/compare_repair.py {RUN} repeat

The diagnostic returns 0 on identical records and 2 when only rejected failure counts
differ. A changed verdict, edit, baseline, control or patch is an error.

Recheck the five patches against additional inputs generated after the study.

/usr/bin/python3 -B scripts/bench/quixbugs_checks.py --suite suite --results {RUN} --verify

For a comparison of all exit codes, edit counts, states and patches, run this command.
It reports mismatches and exits 2 if any occurred. The CLI is distributed separately.

/usr/bin/python3 -B scripts/bench/quixbugs_cli.py --suite suite --results {RUN} --binary /absolute/path/to/permagent

The checked executable had SHA-256 {cli["binary_sha256"]}.
""".encode()
    files["SHA256SUMS"] = "".join(f"{sha(b)}  {p}\n" for p, b in sorted(files.items())).encode()
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    files = collect(args.suite)
    with zipfile.ZipFile(args.out, "x") as archive:
        for path, contents in sorted(files.items()):
            item = zipfile.ZipInfo("permagent-quixbugs/" + path)
            item.external_attr = 0o100644 << 16
            archive.writestr(item, contents, compress_type=zipfile.ZIP_DEFLATED)
    print(f"{sha(args.out.read_bytes())}  {args.out.name}")


if __name__ == "__main__":
    main()
