"""Offline page rendering checks with no model or exercise data."""
import json
import unittest

if __package__:
    from . import polyglot_bundle as bundle
else:
    import polyglot_bundle as bundle


class Report(unittest.TestCase):
    def test_repair_diagnostics_and_responses_are_untrusted(self):
        attempt = dict(task="demo", input_tokens=400, output_tokens=112, tests=4,
                       expected=4, passed=False, result="failed")
        data = {"answers.jsonl": json.dumps(dict(feedback="<script>bad", answer="</pre>output")),
                "verdicts.jsonl": json.dumps(attempt),
                "summary.json": json.dumps(dict(solved=0, tokens=1024, tokens_per_solve=None))}
        page = bundle.render_repair(data)
        self.assertIn("512 repair tokens", page)
        self.assertIn("1,024 total tokens", page)
        self.assertIn("tokens per solve undefined", page)
        self.assertIn("&lt;script&gt;", page)
        self.assertNotIn("</pre>output", page)
        data["answers.jsonl"] = json.dumps(dict(feedback="personal /Users/person", answer=""))
        with self.assertRaises(ValueError):
            bundle.render_repair(data)

    def test_untrusted_text_and_no_cost_values(self):
        attempts = [dict(profile=p, input_tokens=None, output_tokens=None, tests=0,
                         task="demo", result="interrupted", passed=False, expected=1)
                    for p in ("compact", "full")]
        result = dict(tokens_per_solve=None, solved=0, input_tokens=None, output_tokens=None, tokens=None)
        paired = dict(both_solved=0, full_only_solved=0, compact_only_solved=0, neither_solved=34,
                      paired_bootstrap_95_tokens_per_solve=None)
        page = bundle.render(dict(full=result, compact=result, paired=paired), attempts,
                             [{"answer": "</pre><script>alert(42)</script>"}] * 2)
        self.assertNotIn("<script>", page)
        self.assertIn("Unknown", page)
        self.assertEqual(page.count("&lt;script&gt;"), 2)
        self.assertEqual(page.count("<details>"), 1)


if __name__ == "__main__":
    unittest.main()
