"""Synthetic paired rows. No models, fixture downloads or benchmark execution."""
import unittest

if __package__:
    from .polyglot_stats import compare
else:
    from polyglot_stats import compare


class ComparisonTests(unittest.TestCase):
    def setUp(self):
        self.rows = [
            dict(task=f"t{i:02}", profile=p, passed=i < 20 if p == "full" else 1 <= i < 26,
                 input_tokens=10 if p == "full" else 4, output_tokens=2, api_usd=0.25, seconds=1.5)
            for i in range(34) for p in ("full", "compact")
        ]

    def test_disagreements_failures_and_seeded_intervals(self):
        report = compare(self.rows)
        self.assertEqual(compare(reversed(self.rows)), report)
        full, compact, paired = report["full"], report["compact"], report["paired"]
        self.assertEqual((full["solved"], compact["solved"]), (20, 25))
        self.assertEqual(full["tokens_per_solve"], 34 * 12 / 20)
        self.assertEqual(compact["tokens_per_solve"], 34 * 6 / 25)
        self.assertEqual(full["api_usd"], 8.5)
        self.assertEqual(compact["seconds"], 51)
        self.assertEqual((paired["both_solved"], paired["neither_solved"]), (19, 8))
        self.assertEqual((paired["full_only_solved"], paired["compact_only_solved"]), (1, 6))
        self.assertEqual(paired["mcnemar_exact_two_sided_p"], 2 * (1 + 7) / 128)
        self.assertEqual((paired["seed"], paired["draws"]), (20261214, 10000))
        self.assertEqual(paired["compact_minus_full_rate"], 5 / 34)
        self.assertEqual(paired["paired_bootstrap_95_rate"], [0, 10 / 34])
        self.assertAlmostEqual(paired["compact_minus_full_tokens_per_solve"], -12.24)
        lo, hi = paired["paired_bootstrap_95_tokens_per_solve"]
        self.assertAlmostEqual(lo, -19.42857143)
        self.assertAlmostEqual(hi, -8.46640316)

    def test_oracle_charges_second_call_only_on_failure(self):
        oracle = compare(self.rows)["offline_oracle"]
        a, b = oracle["full_then_compact"], oracle["compact_then_full"]
        for row in (a, b):
            self.assertEqual((row["solved"], row["tasks"]), (26, 34))
            self.assertEqual(row["api_usd"], 0.25 * row["calls"])
            self.assertEqual(row["seconds"], 1.5 * row["calls"])
        self.assertEqual((a["calls"], a["tokens"]), (34 + 14, 34 * 12 + 14 * 6))
        self.assertEqual((b["calls"], b["tokens"]), (34 + 9, 34 * 6 + 9 * 12))

    def test_unknowns_propagate_only_to_affected_metrics_and_orders(self):
        # Compact succeeds on t01, so compact-first never incurs this full call.
        self.rows[2].update(output_tokens=None, seconds=None, api_usd=None)
        report = compare(self.rows)
        for row in (report["full"], report["offline_oracle"]["full_then_compact"]):
            self.assertGreater(row["input_tokens"], 0)
            for field in ("output_tokens", "api_usd", "seconds", "tokens", "tokens_per_solve"):
                self.assertIsNone(row[field])
        self.assertEqual(report["offline_oracle"]["compact_then_full"]["tokens"], 312)
        paired = report["paired"]
        self.assertIsNone(paired["compact_minus_full_tokens_per_solve"])
        self.assertIsNone(paired["paired_bootstrap_95_tokens_per_solve"])
        self.assertEqual(paired["paired_bootstrap_95_rate"], [0, 10 / 34])

    def test_paired_resampling_keeps_identical_profiles_together(self):
        for i, row in enumerate(self.rows):
            row.update(passed=i // 2 < 16, input_tokens=i // 2, api_usd=0)
        paired = compare(self.rows)["paired"]
        self.assertEqual(paired["mcnemar_exact_two_sided_p"], 1)
        self.assertEqual(paired["paired_bootstrap_95_rate"], [0, 0])
        self.assertEqual(paired["paired_bootstrap_95_tokens_per_solve"], [0, 0])

    def test_zero_solve_draws_are_never_silently_discarded(self):
        for row in self.rows:
            row["passed"] = row["task"] == "t00"
        paired = compare(self.rows)["paired"]
        self.assertEqual(paired["compact_minus_full_tokens_per_solve"], -204)
        self.assertGreater(paired["undefined_token_draws"], 0)
        self.assertIsNone(paired["paired_bootstrap_95_tokens_per_solve"])
        for row in self.rows:
            row["passed"] = False
        report = compare(self.rows)
        self.assertEqual(report["paired"]["undefined_token_draws"], 10000)
        self.assertIsNone(report["compact"]["tokens_per_solve"])
        self.assertIsNone(report["offline_oracle"]["compact_then_full"]["tokens_per_solve"])

    def test_reject_incomplete_duplicate_extra_or_unmatched_attempts(self):
        for rows in (self.rows[:-1], self.rows[:-2], self.rows + self.rows[:1],
                     self.rows[:-1] + self.rows[1:2], self.rows[:-1] + [dict(self.rows[-1], task="z")],
                     self.rows + [dict(r, task="new") for r in self.rows[:2]]):
            with self.assertRaises(ValueError):
                compare(rows)

    def test_fields_are_strict(self):
        for key, value in (("profile", "other"), ("task", " "), ("passed", 1),
                           ("input_tokens", True), ("output_tokens", 1.5), ("input_tokens", -1),
                           ("seconds", float("inf")), ("api_usd", float("nan")), ("seconds", -1)):
            with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                compare([{**self.rows[0], key: value}] + self.rows[1:])
        del self.rows[0]["seconds"]
        with self.assertRaises(ValueError):
            compare(self.rows)


if __name__ == "__main__":
    unittest.main()
