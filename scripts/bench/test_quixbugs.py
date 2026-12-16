"""Offline regression checks. No downloaded fixtures or generated code execution."""
import json
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

if __package__:
    from . import compare_repair, quixbugs_bundle as bundle, quixbugs_checks as checks
else:
    import compare_repair
    import quixbugs_bundle as bundle
    import quixbugs_checks as checks


class QuixBugs(unittest.TestCase):
    def test_replay_diagnostic_only_tolerates_rejected_failure_counts(self):
        original = bundle.ROOT / bundle.RUN
        rows = list(map(json.loads, (original / "results.jsonl").read_bytes().splitlines()))
        report = json.loads((original / "summary.json").read_bytes())
        self.assertEqual(compare_repair.compare(original, original)["rejected_edit_differences"], [])
        rejected = next(a for r in rows for a in r["attempts"] if a["failures"])
        with TemporaryDirectory() as tmp:
            repeat = Path(tmp)

            def compare():
                raw = "".join(json.dumps(row, sort_keys=True) + "\n" for row in rows).encode()
                report["results_sha256"] = bundle.sha(raw)
                (repeat / "summary.json").write_text(json.dumps(report))
                (repeat / "results.jsonl").write_bytes(raw)
                return compare_repair.compare(original, repeat)

            rejected["failures"] = None
            self.assertEqual(len(compare()["rejected_edit_differences"]), 1)
            rejected["failures"] = 0
            with self.assertRaises(ValueError):
                compare()
            rejected["failures"] = None
            rejected["sha256"] = "0" * 64
            with self.assertRaises(ValueError):
                compare()

    def test_multiline_call_and_modified_diff(self):
        before = "x = (\n    f(a, b))\n"
        after = before.replace("a, b", "b, a")
        row = dict(name="sample", attempts=[dict(line=1, sha256=checks.study.digest(after.encode()))],
                   patch=checks.study.patch("sample", before, after))
        self.assertEqual(checks.recover(row, before), after)
        row["patch"] = row["patch"].replace("b, a", "b, b")
        with self.assertRaises(ValueError):
            checks.recover(row, before)

    def test_all_40_outcomes_and_controls_are_counted(self):
        folder = bundle.ROOT / bundle.RUN
        report = json.loads((folder / "summary.json").read_bytes())
        raw = (folder / "results.jsonl").read_bytes()
        self.assertEqual(bundle.sha(raw), report["results_sha256"])
        self.assertEqual(bundle.sha(bundle.study.INDEX.read_bytes()), bundle.study.PIN)
        rows = list(map(json.loads, raw.splitlines()))
        self.assertEqual(len(rows), len({r["name"] for r in rows}))
        self.assertEqual(len(rows), 40)
        self.assertEqual(sum(r["tests"] for r in rows), 276)
        self.assertEqual(sum(len(r["attempts"]) for r in rows), report["attempts"])
        self.assertTrue(all(len(r["attempts"]) <= 12 and r["reference_passed"] for r in rows))
        self.assertEqual([r["name"] for r in rows if r["state"] == "incomplete"], report["incomplete"])
        for row in rows:
            self.assertEqual(row["passed"], bool(row.get("patch")))
            if row["passed"]:
                self.assertGreater(row["baseline_failures"], 0)
                self.assertTrue(row["attempts"][-1]["confirmed"])
                self.assertEqual(row["attempts"][-1]["failures"], 0)
        self.assertEqual([r["name"] for r in rows if r["passed"]], list(checks.CHECKS))
        extra = json.loads((folder / "extra.json").read_bytes())
        self.assertEqual({n: v["cases"] for n, v in extra.items()}, {n: v[0] for n, v in checks.CHECKS.items()})
        rows[0]["patch"] = "</pre><script>alert(1)</script>"
        cli = json.loads((folder / "cli.json").read_bytes())
        self.assertEqual(cli["matched_patches"], report["solved"])
        self.assertEqual(cli["results_sha256"], report["results_sha256"])
        self.assertEqual(cli["checked"], cli["verified"] + len(cli["mismatches"]))
        page = bundle.review(rows, report, cli, extra).decode()
        self.assertIn("39/40 CLI results matched", page)
        self.assertIn("For mergesort", page)
        self.assertEqual(page.count("<details "), 40)
        self.assertIn("&lt;script&gt;", page)
        self.assertNotIn("<script>", page)


if __name__ == "__main__":
    unittest.main()
