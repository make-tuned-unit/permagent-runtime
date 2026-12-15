"""Post-study behavioral checks for both test-passing model suggestions."""
import argparse
import json
from pathlib import Path

if __package__:
    from . import quixbugs_line_score as score
else:
    import quixbugs_line_score as score

STUDY = score.run.HERE / "results/quixbugs-line-20261215"
CHECKS = {
    "detect_cycle": """import unittest
from detect_cycle import detect_cycle

class Node:
    successor = None

class Cases(unittest.TestCase):
    def test_lists(self):
        # Require an actual boolean, including when the answer is false.
        for n in range(1, 33):
            for target in range(-1, n):
                nodes = [Node() for _ in range(n)]
                for a, b in zip(nodes, nodes[1:]):
                    a.successor = b
                if target >= 0:
                    nodes[-1].successor = nodes[target]
                with self.subTest(length=n, target=target):
                    self.assertIs(detect_cycle(nodes[0]), target >= 0)
""",
    "is_valid_parenthesization": """import unittest
from itertools import product
from is_valid_parenthesization import is_valid_parenthesization

class Cases(unittest.TestCase):
    def test_all_strings(self):
        for size in range(11):
            for symbols in product('()', repeat=size):
                text = rest = ''.join(symbols)
                while '()' in rest:
                    rest = rest.replace('()', '')
                with self.subTest(text=text):
                    self.assertIs(is_valid_parenthesization(text), not rest)
"""}


def run(suite):
    study = score.study
    index, data = study.fixtures(suite)
    _, rows, _ = score.inputs(STUDY)
    verdicts = list(map(json.loads, (STUDY / "verdicts.jsonl").read_bytes().splitlines()))
    out = {}
    for row, verdict in zip(rows, verdicts):
        if verdict["checks"] != [0, 0]:
            continue
        name = row["task"]
        source = data[name][0]
        after = score.line.candidate(source, row["answer"])
        study.require(study.digest(after.encode()) == verdict["sha256"], "Different candidate")
        reference = study.read(suite, index, f"correct_python_programs/{name}.py")
        out[name] = dict(cases=560 if name == "detect_cycle" else 2047)
        for k, text in [("original", source), ("proposal", after), ("reference", reference)]:
            result = study.repair.sandbox.check(name, text, {}, {"test_extra": CHECKS[name]}, 1)
            study.require(result is not None, "Incomplete behavioral check")
            out[name][k + "_failures"] = result[0]
    study.require(set(out) == set(CHECKS), "Changed passing population")
    return json.dumps(out, sort_keys=True, indent=2) + "\n"


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--suite", type=Path, required=True)
    p.add_argument("--verify", action="store_true")
    args = p.parse_args()
    report = run(args.suite)
    if args.verify:
        score.require((STUDY / "extra.json").read_text() == report, "Additional checks differ")
    print(report, end="")
