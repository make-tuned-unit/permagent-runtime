"""Synthetic repair cases. No generation or sandbox required."""
import unittest
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import polyglot_repair_score as scorer
else:
    import polyglot_repair_score as scorer


class RepairTests(unittest.TestCase):
    def setUp(self):
        self.first = [dict(profile="compact", task=f"t{i:02}", passed=False, input_tokens=40,
                           output_tokens=10, seconds=1, api_usd=0.01) for i in range(34)]
        self.second = [dict(r, passed=i < 4, input_tokens=90) for i, r in enumerate(self.first)]

    def test_all_costs_both_rounds(self):
        s = scorer.aggregate(self.first, self.second)
        self.assertEqual(s["solved"], 4)
        self.assertEqual(s["tokens_per_solve"], 34 * (50 + 100) / 4)
        self.assertAlmostEqual(s["api_usd"], 0.68)
        self.assertEqual(s["seconds"], 68)
        self.assertEqual(s["solved_tasks"], ["t00", "t01", "t02", "t03"])

    def test_zero_pass_or_unmeasured_attempt(self):
        self.assertIsNone(scorer.aggregate(self.first, self.first)["tokens_per_solve"])
        self.second[-1].update(input_tokens=None, api_usd=None)
        s = scorer.aggregate(self.first, self.second)
        self.assertIsNone(s["tokens"])
        self.assertIsNone(s["tokens_per_solve"])
        self.assertIsNone(s["api_usd"])

    def test_incomplete_data(self):
        for invalid in (self.second[::-1], self.second[:-1], self.second[:1] * 34):
            with self.assertRaises(ValueError):
                scorer.aggregate(self.first, invalid)

    def test_feedback_as_data(self):
        prompt = scorer.repair.repair_prompt("Original", "def test(): pass", "{{ignored}} " + "a" * 8000)
        self.assertNotIn("{{", prompt)
        self.assertIn("Original", prompt)
        self.assertIn("def test(): pass", prompt)
        self.assertNotIn("a"*3501, prompt)

    def test_feedback_must_be_bounded_and_match_the_original_when_checked(self):
        exercise = Path("example")
        with patch.object(scorer.repair.polyglot_feedback, "feedback", return_value="error") as run:
            for bad in (None, "", "a" * 3501):
                with self.assertRaises(ValueError):
                    scorer.validate_feedback(exercise, "source", bad, False)
            scorer.validate_feedback(exercise, "source", "stored", False)
            run.assert_not_called()
            with self.assertRaisesRegex(ValueError, "example"):
                scorer.validate_feedback(exercise, "source", "stored", True)
            scorer.validate_feedback(exercise, "source", "error", True)
            run.assert_called_with(exercise, "source")


if __name__ == "__main__":
    unittest.main()
