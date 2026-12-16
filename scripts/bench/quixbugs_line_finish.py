"""Continue the frozen run after a CRLF in the final input stopped prompt assembly."""
import argparse
from datetime import datetime, timezone
import json
from pathlib import Path

import quixbugs_line_run as run

require, sha = run.study.require, run.study.digest


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--suite", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--binary", type=Path, required=True)
    args = p.parse_args()
    binary = args.binary.resolve(strict=True)
    _, data = run.study.fixtures(args.suite)
    manifest = (args.out / "manifest.json").read_bytes()
    require(sha(manifest) == "c0e430befac5b3f6f2e0fd05394dc7d4b7911116a362b68023910af075c5a205"
            and run.scripts() == json.loads(manifest)["scripts"], "Different run")
    require(run.file_sha(binary) == run.BINARY and run.line.deployment(run.MODEL) == run.DIGEST,
            "Different deployment")
    for i, (name, (source, _, _)) in enumerate(data.items(), 1):
        path = args.out / f"{i:02}.json"
        normalized = source.replace("\r\n", "\n")
        digest = sha(run.line.prompt(normalized).encode())
        if i < 40:
            row = json.loads(path.read_bytes())
            require(name == row["task"] and digest == row["prompt_sha256"] and normalized == source,
                    "Earlier input changed")
            continue
        require(name == "wrap" and source.count("\r\n") == 1, "Unexpected final prompt")
        claim = dict(task=name, started=datetime.now(timezone.utc).isoformat(), prompt_sha256=digest,
                     normalized_crlf=1, continuation_sha256=run.file_sha(Path(__file__)))
        with path.open("x") as f:
            json.dump(dict(claim, error="interrupted"), f)
        row = run.line.generate(binary, run.MODEL, normalized, run.DIGEST)
        require(row["prompt_sha256"] == digest, "Changed prompt")
        tmp = path.with_suffix(".tmp")
        tmp.write_text(json.dumps(dict(row, **claim), sort_keys=True))
        tmp.replace(path)
        print(i, name, row.get("error", "ok"), row["seconds"])
    require(run.file_sha(binary) == run.BINARY, "Binary changed")


if __name__ == "__main__":
    main()
