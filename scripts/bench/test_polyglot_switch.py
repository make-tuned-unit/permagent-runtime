"""Independent regression checks on synthetic and frozen repair inputs."""
from pathlib import Path
import json
import unittest

if __package__:
    from . import polyglot_switch_score as scorer
    from . import polyglot_switch_bundle as bundle
else:
    import polyglot_switch_score as scorer
    import polyglot_switch_bundle as bundle

switch = scorer.switch


class Switch(unittest.TestCase):
    def setUp(self):
        self.base = [dict(task=str(i).zfill(2), profile="compact", passed=False, source_sha256="first",
                          input_tokens=10, output_tokens=2, seconds=1, api_usd=0) for i in range(34)]
        self.same = [dict(r, input_tokens=20) for r in self.base]
        self.alt = [dict(r, profile="alternate", source_sha256="different", passed=i < 5, input_tokens=30)
                    for i, r in enumerate(self.base)]

    def test_paired_accounting_and_exact_test(self):
        result = scorer.summarize(self.base, self.same, self.alt)
        self.assertEqual(result["same"]["repeated_tokens"], 22 * 34)
        self.assertEqual(result["alternate"]["repeated_tokens"], 0)
        self.assertEqual(result["alternate"]["tokens_per_solve"], 44 * 34 / 5)
        self.assertEqual(result["alternate"]["second_turn_tokens"], 32 * 34)
        self.assertEqual(result["paired"]["mcnemar_exact_two_sided_p"], 0.0625)
        self.same[0]["passed"] = True
        self.same[-1]["passed"] = True
        paired = scorer.summarize(self.base, self.same, self.alt)["paired"]
        self.assertEqual(paired["both"], 1)
        self.assertEqual(paired["same_only"], ["33"])
        self.assertEqual(paired["mcnemar_exact_two_sided_p"], 0.375)

    def test_missing_usage_keeps_denominator(self):
        self.alt[0].update(passed=False, operational_error="timeout", input_tokens=None, api_usd=None)
        result = scorer.summarize(self.base, self.same, self.alt)["alternate"]
        self.assertIsNone(result["tokens_per_solve"])
        self.assertIsNone(result["second_turn_tokens"])
        self.assertIsNone(result["api_usd"])
        self.assertEqual(result["solved"], 4)
        self.assertEqual(result["tasks"], 34)
        self.assertEqual(result["operational_errors"], 1)
        self.assertEqual(result["measured_calls"], 67)
        self.assertEqual(result["measured_tokens"], 34 * 12 + 33 * 32)
        self.assertEqual(result["operational_failures"], {"00": "timeout"})

    def test_wrong_attempts(self):
        for rows in (self.same, self.alt[1:], self.alt[::-1], self.alt[:1] * 34):
            with self.assertRaises(ValueError):
                scorer.summarize(self.base, self.same, rows)

    def test_helper_does_not_change_comparator(self):
        self.assertEqual(switch.local_helper().MODEL, switch.MODEL)
        self.assertNotEqual(switch.repair.propose.MODEL, switch.MODEL)

    def test_offline_page_escapes_answers_and_flags_incomplete_usage(self):
        self.alt[-1].update(input_tokens=None, operational_error="timeout")
        report = scorer.summarize(self.base, self.same, self.alt)
        a = dict(task="x", prompt_sha256="abc", feedback="<script>bad", answer="</pre>bad")
        v = dict(passed=False, result="failed", tests=1, expected=1)
        page = bundle.render(report, [(a, v)], [(a, v)])
        self.assertNotIn("<script>", page)
        self.assertIn("&lt;script&gt;", page)
        self.assertIn("67 / 68", page)
        self.assertIn("Unknown", page)
        with self.assertRaisesRegex(ValueError, "Different repair prompts"):
            bundle.render(report, [(a, v)], [(dict(a, prompt_sha256="new"), v)])

    def test_changed_prompt_or_model_rejected(self):
        file = Path(__file__).parent / "results/polyglot-python-20261214/repair/answers.jsonl"
        row = json.loads(file.read_bytes().splitlines()[0])
        row.update(profile="alternate", prompt_sha256=switch.score.sha(b"task"), system_sha256=switch.SYSTEM)
        with self.assertRaisesRegex(ValueError, "deployment"):
            switch.validate(row, row["task"], "task")
        row["calls"][0]["model"] = switch.MODEL
        switch.validate(row, row["task"], "task")
        with self.assertRaisesRegex(ValueError, "request"):
            switch.validate(row, row["task"], "changed")


if __name__ == "__main__":
    unittest.main()
