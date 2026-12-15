#!/usr/bin/env python3
"""Generate one answer per OpenAI HumanEval prompt through an isolated local Permagent CLI."""
import argparse
import datetime as dt
import gzip
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import signal
import sqlite3
import subprocess
import tempfile
import time
from contextlib import closing
from urllib.request import build_opener, ProxyHandler

DATA_SHA = "b796127e635a67f93fb35c04f4cb03cf06f38c8072ee7cee8833d7bee06979ef"
RECIPE = {
    "version": "1.0.0", "title": "Single function", "description": "Single function generation",
    "settings": {"temperature": 0.0},
    "instructions": ("Return a single fenced Python code block containing the completed function. "
                     "Include imports. Do not include tests, examples, or explanations. Do not use tools."),
}
PREFIX = ("Implement the Python function below. Follow its docstring and preserve its signature. "
          "Reply only with the complete working Python code, including any required imports, "
          "in one python code block. No tests, no examples, no tools.\n\n")
TIMEOUT = 180
SANDBOX = """
(version 1)
(allow default)
(deny file-write*)
(allow file-write* (subpath (param "WORKSPACE")) (literal "/dev/null"))
(deny network*)
(allow network-outbound (remote ip "localhost:11434"))
"""
HOST = "http://127.0.0.1:11434"


def sha(data):
    return hashlib.sha256(data).hexdigest()


def load_tasks(path):
    raw = path.read_bytes()
    if sha(raw) != DATA_SHA:
        raise ValueError("Unknown HumanEval dataset digest")
    tasks = [json.loads(line) for line in gzip.decompress(raw).splitlines()]
    if [r["task_id"] for r in tasks] != [f"HumanEval/{i}" for i in range(164)]:
        raise ValueError("Task list changed")
    return tasks


def now():
    return dt.datetime.now(dt.timezone.utc).isoformat()


def get_api(path):
    with build_opener(ProxyHandler({})).open(HOST + path, timeout=10) as res:
        return json.load(res)


def model_sha(model):
    matches = [x["digest"] for x in get_api("/api/tags")["models"] if x["name"] == model]
    if len(matches) != 1 or len(matches[0]) != 64:
        raise ValueError("Need one installed Ollama model with exact tag")
    return matches[0]


def extract(text):
    obj, _ = json.JSONDecoder().raw_decode(text[text.index('{\n  "messages":'):])
    return "".join(block["text"] for msg in obj["messages"] if msg["role"] == "assistant"
                   for block in msg["content"] if block["type"] == "text")


def inspect_run(root, prompt, model):
    logs = list((root / "profile/logs").glob("llm_request.*.jsonl"))
    reqs = [x["input"] for f in logs for x in map(json.loads, f.read_text().splitlines()) if "input" in x]
    db = root / "profile/spectral/permagent.db"
    with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
        conn.row_factory = sqlite3.Row
        calls = [dict(r) for r in conn.execute(
            "SELECT provider,model,cost_tier,input_tokens,output_tokens,cost_usd,tool_call_count FROM cost_ledger")]
    row = {"calls": calls, "requests": len(reqs), "verified": False}
    if len(reqs) == len(calls) == 1:
        req, call = reqs[0], calls[0]
        row["system_sha256"] = sha(req["messages"][0]["content"].encode())
        row["verified"] = (
            call["provider"] == "ollama" and call["model"] == req["model"] == model
            and call["cost_tier"] == "local_free" and call["cost_usd"] == 0
            and call["tool_call_count"] == 0 and call["input_tokens"] > 0 and call["output_tokens"] > 0
            and req["options"].get("temperature") == 0 and len(req["messages"]) == 2
            and req["messages"][1]["role"] == "user"
            and req["messages"][1]["content"].split("\n<info-msg>", 1)[0].strip() == (PREFIX + prompt).strip())
    return row


def generate(binary, model, prompt):
    with tempfile.TemporaryDirectory(prefix="perm-function-") as folder:
        root = Path(folder).resolve()
        task = root / "task.yaml"
        task.write_text(json.dumps(dict(RECIPE, prompt=PREFIX + prompt)))
        env = {"HOME": str(root), "TMPDIR": str(root), "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
               "PERMAGENT_PATH_ROOT": str(root / "profile"), "PERMAGENT_DISABLE_KEYRING": "1",
               "GOOSE_MODE": "auto", "NO_COLOR": "1", "OLLAMA_HOST": HOST,
               "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1"}
        argv = ["/usr/bin/sandbox-exec", "-D", f"WORKSPACE={root}", "-p", SANDBOX,
                str(binary), "run", "--no-profile", "--max-turns", "1", "--provider", "ollama",
                "--model", model, "--output-format", "json", "--recipe", str(task)]
        start = time.monotonic()
        row = {"verified": False, "started": now(), "prompt_sha256": sha(prompt.encode()), "answer": ""}
        with subprocess.Popen(argv, cwd=root, env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                              errors="replace", start_new_session=True) as proc:
            try:
                stdout, stderr = proc.communicate(timeout=TIMEOUT)
            except (subprocess.TimeoutExpired, KeyboardInterrupt) as exc:
                os.killpg(proc.pid, signal.SIGKILL)
                stdout, stderr = proc.communicate()
                if isinstance(exc, KeyboardInterrupt):
                    raise
                row["error"] = "timeout"
        row.update(exit_code=proc.returncode, seconds=round(time.monotonic()-start, 3))
        try:
            row.update(inspect_run(root, prompt, model))
            row["answer"] = extract(stdout)
        except (KeyError, ValueError, OSError, IndexError, TypeError, sqlite3.Error) as exc:
            row.setdefault("error", type(exc).__name__)
        if proc.returncode or not row["verified"] or not row["answer"]:
            row.setdefault("error", "unverified")
            print(stderr[-280:], stdout[-140:], flush=True)
        return row


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--dataset", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--binary", type=Path, default=shutil.which("permagent"))
    p.add_argument("--model", default="qwen2.5-coder:7b")
    p.add_argument("--probe", action="store_true")
    args = p.parse_args()
    binary = Path(args.binary).resolve()
    tasks = load_tasks(args.dataset)
    if args.probe:
        print(json.dumps(generate(binary, args.model, "def square(x):\n    \"\"\"Return x squared.\"\"\"\n"), indent=2))
        return
    manifest = dict(dataset_sha256=DATA_SHA, task_ids=[t["task_id"] for t in tasks],
                    cli_sha256=hashlib.file_digest(binary.open("rb"), "sha256").hexdigest(),
                    cli_version=subprocess.check_output([binary, "--version"], text=True).strip(),
                    model=args.model, model_digest=model_sha(args.model), ollama=get_api("/api/version")["version"],
                    generator_sha256=sha(Path(__file__).read_bytes()), recipe=RECIPE, prefix=PREFIX, timeout=TIMEOUT,
                    platform=platform.platform(), python=platform.python_version(), samples_per_task=1)
    args.out.mkdir(parents=True, exist_ok=True)
    path = args.out / "manifest.json"
    if path.exists():
        if json.loads(path.read_text()) != manifest:
            raise SystemExit("Run identity changed. Start a distinct run.")
    else:
        with path.open("x") as f:
            json.dump(manifest, f, indent=2)
    for i, task in enumerate(tasks):
        file = args.out / f"{i:03}.json"
        if file.exists():
            continue
        if model_sha(args.model) != manifest["model_digest"]:
            raise SystemExit("Model digest changed")
        # Claim before dispatch. Interrupted attempts stay in the denominator.
        with file.open("x") as f:
            json.dump(dict(task_id=task["task_id"], verified=False, answer="", error="interrupted"), f)
        row = generate(binary, args.model, task["prompt"])
        row["task_id"] = task["task_id"]
        temp = file.with_suffix(".tmp")
        temp.write_text(json.dumps(row, indent=2))
        temp.replace(file)
        print(i+1, row.get("error", "ok"), row["seconds"], len(row["answer"]), flush=True)
        if i == 0 and not row["verified"]:
            raise SystemExit("First request unverified. Check setup before continuing.")


if __name__ == "__main__":
    main()
