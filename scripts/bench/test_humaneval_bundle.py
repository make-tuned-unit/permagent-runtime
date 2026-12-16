import html
import unittest

if __package__:
    from . import humaneval_bundle as bundle
else:
    import humaneval_bundle as bundle


class ReportTests(unittest.TestCase):
    def test_response_is_data_not_markup_and_unknown_cost_stays_unknown(self):
        hostile = '</pre><script>alert("example")</script>'
        page = bundle.render(
            {"model": "example", "cli_version": "0"},
            {"tasks": 1, "observed_tokens": {"input_tokens": 0, "output_tokens": 0},
             "local_api_usd": None, "observed_tokens_per_solve": None, "solved": 0,
             "operational_failures": 1, "pass_at_1": 0},
            [{"answer": hostile}], [{"result": "failed", "passed": False}],
            [{"entry_point": "example", "prompt": hostile}])
        self.assertNotIn("<script", page)
        self.assertEqual(page.count(html.escape(hostile)), 2)
        self.assertIn("Unknown</strong>Local API", page)
        self.assertIn('href="#t0"', page)

    def test_private_host_context_flagged(self):
        for text in ("<info-msg>", "/Users/example/", "host.local", "/private/tmp/a"):
            self.assertRegex(text, bundle.PRIVATE)


if __name__ == "__main__":
    unittest.main()
