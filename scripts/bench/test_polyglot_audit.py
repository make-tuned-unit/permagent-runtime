"""Offline regressions against copies of the checked-in Python pilot."""
import json
import shutil
import tempfile
import unittest
from pathlib import Path

if __package__:
    from . import polyglot_audit as audit
else:
    import polyglot_audit as audit


class PolyglotAuditTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = shutil.copytree(audit.RESULTS, Path(temp.name) / "pilot")
        self.path = self.root / "deepseek-chat" / "affine-cipher.json"
        self.record = json.loads(self.path.read_bytes())

    def blocked(self, record):
        self.path.write_text(json.dumps(record))
        report = audit.audit(self.root)
        self.assertEqual("blocked", report["status"])
        self.assertTrue(report["issues"])
        self.assertIsNone(report["paired"])
        self.assertIsNone(report["runs"]["deepseek-chat"]["cost_per_solved_usd"])
        return report

    def test_pilot_is_reproducible_and_cost_includes_failed_attempt(self):
        report = audit.audit(self.root)
        self.assertEqual(report, audit.audit(self.root))
        self.assertEqual("historical_pilot_only", report["status"])
        self.assertEqual(["deepseek-chat", "haiku-4.5"], report["left_right"])
        a, b = (report["runs"][k] for k in report["left_right"])
        self.assertEqual((9, 10), (a["solved"], b["solved"]))
        self.assertEqual((1.610465, 2.345496), (a["total_cost_usd"], b["total_cost_usd"]))
        self.assertEqual(round(1.610465 / 9, 6), a["cost_per_solved_usd"])
        self.assertEqual(["custom_deepseek/deepseek-v4-flash"], a["ledger_models"])
        self.assertEqual(["bowling.py"], a["tasks"]["bowling"]["untouched"])
        self.assertEqual(183, a["tests_reported"])
        self.assertEqual(a["tests_reported"], b["tests_reported"])
        self.assertEqual([0.722467, 1.0], b["pass_fraction_wilson_95"])
        pair = report["paired"]
        self.assertEqual((9, 0, 1), (pair["both_solved"], pair["left_only_solved"],
                                     pair["right_only_solved"]))
        self.assertEqual(1, pair["mcnemar_exact_two_sided_p"])
        lo, hi = pair["paired_bootstrap_percentile_95_usd"]
        self.assertLess(lo, 0)
        self.assertGreater(hi, 0)
        self.assertNotIn("stdout_tail", json.dumps(report))

    def test_accounting_never_turns_unknown_into_zero_or_counts_twice(self):
        ledger = self.record["ledger"]
        for field, value in (("cost_usd", None), ("cost_usd", 0), ("cost_usd", -1),
                             ("cost_usd", float("nan")), ("calls", 0), ("db_found", False),
                             ("estimated_price_calls", 1), ("subagent_cost_usd", 99),
                             ("session_id", "20260825_24"), ("models_used", [])):
            with self.subTest(field=field, value=value):
                record = dict(self.record, ledger={**ledger, field: value})
                result = self.blocked(record)
                self.assertIsNone(result["runs"]["deepseek-chat"]["total_cost_usd"])
        ledger["subagent_cost_usd"] = 0.01
        self.path.write_text(json.dumps(self.record))
        result = audit.audit(self.root)["runs"]["deepseek-chat"]
        self.assertEqual(1.610465, result["total_cost_usd"])
        self.assertEqual(0.01, result["subagent_cost_included_usd"])

    def test_inconsistent_or_empty_test_evidence_blocks_comparison(self):
        grade = self.record["grade"]
        for field, value in (("test_files_tampered", {"test.py": "modified"}),
                             ("solution_files_untouched", ["affine_cipher.py"]),
                             ("test_timeout", True), ("passed", False), ("method", ""),
                             ("test_output_tail", "Ran 0 tests in 0.1s\n\nOK"),
                             ("test_output_tail", "Ran 1 test in 0.1s\n\nOK")):
            with self.subTest(field=field, value=value):
                self.blocked(dict(self.record, grade={**grade, field: value}))
        self.blocked(dict(self.record, grade=None))

    def test_only_matching_tasks_protocols_and_pinned_test_hashes(self):
        for field, value in (("max_turns", 5), ("recipe_sha256", "0" * 64),
                             ("base_recipe_sha256", "1" * 64), ("task", "wrong"),
                             ("timed_out", True), ("exit_code", 1)):
            with self.subTest(field=field):
                self.blocked({**self.record, field: value})
        self.path.unlink()
        self.assertEqual("blocked", audit.audit(self.root)["status"])
        path = self.root / "manifest.json"
        manifest = json.loads(path.read_bytes())
        manifest["tasks"][0]["test_sha256"].clear()
        path.write_text(json.dumps(manifest))
        with self.assertRaisesRegex(ValueError, "test_sha256"):
            audit.audit(self.root)

    def test_zero_solves_has_no_cost_per_solve_or_interval(self):
        for path in self.path.parent.glob("*.json"):
            record = json.loads(path.read_bytes())
            grade = record["grade"]
            grade["passed"] = False
            grade["test_output_tail"] = grade["test_output_tail"].replace("OK", "FAILED (failures=1)")
            path.write_text(json.dumps(record))
        result = audit.audit(self.root)
        self.assertIsNone(result["runs"]["deepseek-chat"]["cost_per_solved_usd"])
        self.assertIsNone(result["paired"]["paired_bootstrap_percentile_95_usd"])
        self.assertEqual(10_000, result["paired"]["undefined_draws"])


if __name__ == "__main__":
    unittest.main()
