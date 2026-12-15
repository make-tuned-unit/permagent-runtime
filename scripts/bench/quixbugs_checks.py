#!/usr/bin/env python3
"""Post-study checks for the five recorded patches. No search or changes to the score."""
import argparse
import json
from pathlib import Path
import textwrap

if __package__:
    from . import quixbugs as study
else:
    import quixbugs as study

# Written after inspecting the results. Compare with standard library operations,
# exhaustive subset enumeration, and direct expression arithmetic.
CHECKS = {
    "gcd": (4096, """
        for a, b in product(range(64), repeat=2):
            check(gcd(a, b), math.gcd(a, b))
    """),
    "knapsack": (3069, """
        for n in range(5):
            for items in product(((1, 1), (2, 4), (3, 5), (4, 2)), repeat=n):
                totals = [(sum(w for w, v in subset), sum(v for w, v in subset))
                          for k in range(n + 1) for subset in combinations(items, k)]
                for limit in range(9):
                    check(knapsack(limit, list(items)), max(v for w, v in totals if w <= limit))
    """),
    "next_permutation": (867, """
        for n in range(2, 7):
            ordered = list(permutations(range(n)))
            for before, after in zip(ordered, ordered[1:]):
                check(next_permutation(list(before)), list(after))
    """),
    "quicksort": (3280, """
        for n in range(8):
            for seq in product((-1, 0, 1), repeat=n):
                check(quicksort(list(seq)), sorted(seq))
    """),
    "rpn_eval": (4032, """
        ops = {'+': operator.add, '-': operator.sub, '*': operator.mul, '/': operator.truediv}
        values = (-3., -2., -1., 1., 2., 3.)
        for a, b, c in product(values + (0.,), values, values):
            for x, y in product(ops, repeat=2):
                check(rpn_eval([a, b, x, c, y]), ops[y](ops[x](a, b), c))
    """),
}


def tests(name):
    count, code = CHECKS[name]
    return f"""import unittest, math, operator
from itertools import permutations, combinations, product
from {name} import {name}

class Extra(unittest.TestCase):
    def test_oracle(self):
        seen = []
        def check(actual, expected):
            self.assertEqual(actual, expected)
            seen.append(True)
{textwrap.indent(textwrap.dedent(code), '        ')}
        self.assertEqual(len(seen), {count})
"""


def recover(row, before):
    # Recover the recorded candidate by hash. Only one-line replacements are expected here.
    added = [s[1:] for s in row["patch"].splitlines() if s.startswith("+") and not s.startswith("+++")]
    study.require(len(added) == 1, "Expected one replacement line")
    lines = before.splitlines(True)
    last = row["attempts"][-1]
    # The expression may start several lines above its modified argument list.
    removed = [s[1:] + "\n" for s in row["patch"].splitlines() if s.startswith("-") and not s.startswith("---")]
    study.require(len(removed) == 1 and lines.count(removed[0]) == 1, "Ambiguous deletion")
    lines[lines.index(removed[0])] = added[0] + "\n"
    after = "".join(lines)
    study.require(study.digest(after.encode()) == last["sha256"] and
                  study.patch(row["name"], before, after) == row["patch"], "Changed patch")
    return after


def run(suite, results):
    index, data = study.fixtures(suite)
    raw = (results / "results.jsonl").read_bytes()
    study.require(study.digest(raw) == "8e7d8ed6fc35aa1b2956829d9a894ac845a646390ac6a27771af7e48b9d2f877",
                  "Expected the original December 15 study")
    passed = {r["name"]: r for r in map(json.loads, raw.splitlines()) if r["passed"]}
    study.require(passed.keys() == CHECKS.keys(), "Unexpected population")
    rows = {}
    for name, row in passed.items():
        before = data[name][0]
        after = recover(row, before)
        reference = study.read(suite, index, "correct_python_programs/" + name + ".py")
        case = {"test_extra": tests(name)}
        verdict = {"cases": CHECKS[name][0]}
        for label, source in (("proposal", after), ("reference", reference), ("baseline", before)):
            outcome = study.repair.sandbox.check(name, source, {}, case, 1)
            verdict[label] = "incomplete" if outcome is None else "failed" if outcome[0] else "passed"
        rows[name] = verdict
    return json.dumps(rows, indent=2, sort_keys=True) + "\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite", type=Path, required=True)
    parser.add_argument("--results", type=Path, required=True)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    report = run(args.suite, args.results)
    if args.verify:
        study.require((args.results / "extra.json").read_text() == report, "Post-study checks differ")
    print(report, end="")
