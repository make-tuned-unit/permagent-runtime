"""No provider calls. Check opt-in, local identity and fail-closed proposal validation."""
from contextlib import redirect_stderr
from io import StringIO
from pathlib import Path
import unittest
from unittest.mock import patch

import repair_local as tool

line = tool.line
TAG = "local:small"
DIGEST = "a" * 64
SOURCE = "def combine(a, b):\n    return min(a, b)\n"
AFTER = SOURCE.replace("min(", "max(")
TESTS = {"check": "test_private_string"}


def receipt():
    return dict(answer="2: return max(a, b)", requests=1, verified=True, exit_code=0,
                calls=[dict(model=TAG, provider="ollama", cost_tier="local_free",
                            tool_call_count=0, cost_usd=0, input_tokens=90, output_tokens=8)])


class Line(unittest.TestCase):
    def test_preserves_indentation_and_refuses_ambiguous_answers(self):
        for answer in ["2: return max(a, b)", "```python\n2: return max(a, b)\n```", "Line 2: return max(a, b)"]:
            self.assertEqual(line.candidate(SOURCE, answer), AFTER)
        for answer in ["2: return max(a,b)\n2: return a", "2: return b\x1b[0m", "0: import os",
                       "2: return min(a, b) # no-op", "2: return (", "3: return b", "x"]:
            self.assertIsNone(line.candidate(SOURCE, answer))

    def test_local_metadata_required(self):
        installed = dict(name=TAG, digest=DIGEST)
        info = dict(model_info={"name": TAG}, capabilities=["completion"])
        for model, show in [(dict(installed, remote_host="host"), info),
                            (installed, dict(info, remote_model="name")), (installed, {}),
                            (dict(installed, digest="wrong"), info)]:
            with patch.object(line, "api", side_effect=[dict(models=[model]), show]):
                with self.assertRaises(ValueError):
                    line.deployment(TAG)
        with patch.object(line, "api", side_effect=[dict(models=[installed]), info]):
            self.assertEqual(line.deployment(TAG), DIGEST)

    def test_invalid_tag_never_contacts_server(self):
        with patch.object(line, "api") as api:
            for tag in ["qwen", "a:b-Cloud", "a:CLOUD", "a:small other", "a://test", "../abc:4"]:
                with self.assertRaises(ValueError):
                    line.deployment(tag)
            api.assert_not_called()

    def test_deployment_swap_invalidates_response(self):
        with patch.object(line, "client") as client, patch.object(line, "deployment", side_effect=[DIGEST, "b"*64]):
            with self.assertRaises(ValueError):
                line.generate(Path("/cli"), TAG, SOURCE, DIGEST)
            client.return_value.generate.assert_called_once_with(Path("/cli"), line.prompt(SOURCE), True)

    def test_no_credit_for_unverified_receipt(self):
        for bad in [dict(error="timeout"), dict(requests=2), dict(verified=False), dict(exit_code=1),
                    dict(calls=[]), dict(answer="")]:
            self.assertFalse(tool.verified(dict(receipt(), **bad), TAG))
        for bad in [dict(model="other"), dict(provider="external"), dict(tool_call_count=1),
                    dict(cost_usd=1), dict(input_tokens=0)]:
            row = receipt()
            row["calls"][0].update(bad)
            self.assertFalse(tool.verified(row, TAG))


class Routing(unittest.TestCase):
    def invoke(self, state="no verified change", count=1, attempts=None):
        offline = dict(state=state, tests=1, attempts=attempts or [], baseline_failures=count)
        with patch.object(tool.repair, "repair", return_value=offline), redirect_stderr(StringIO()):
            return tool.solve(Path("/cli"), TAG, "sample", SOURCE, TESTS, 1)

    def test_no_lookup_when_search_finishes_or_baseline_is_incomplete(self):
        with patch.object(line, "deployment") as lookup:
            for state in ["already passing", "incomplete", "verified proposal"]:
                self.assertEqual(self.invoke(state)[0], state)
            with self.assertRaises(RuntimeError):
                self.invoke(count=0)
            lookup.assert_not_called()

    def test_two_passes_and_no_tests_in_request(self):
        with patch.object(line, "deployment", return_value=DIGEST), patch.object(
                line, "generate", return_value=receipt()) as generate, patch.object(
                tool.repair.sandbox, "check", side_effect=[(0, {}), (0, {})]) as check:
            self.assertEqual(self.invoke(), ("verified proposal", AFTER))
            generate.assert_called_once_with(Path("/cli"), TAG, SOURCE, DIGEST)
            self.assertEqual(check.call_count, 2)
            check.assert_called_with("sample", AFTER, {}, TESTS, 1)

    def test_new_implicit_none_path_refused_even_if_test_uses_truthiness(self):
        source = "def find(node):\n    while True:\n        if not node: return False\n        return True\n"
        suggestion = dict(receipt(), answer="2: while node:")
        offline = dict(state="no verified change", tests=1, baseline_failures=1, attempts=[])
        with patch.object(tool.repair, "repair", return_value=offline), redirect_stderr(StringIO()), \
                patch.object(line, "deployment", return_value=DIGEST), \
                patch.object(line, "generate", return_value=suggestion), \
                patch.object(tool.repair.sandbox, "check") as check:
            self.assertIsNone(tool.solve(Path("/cli"), TAG, "sample", source, TESTS, 1)[1])
            check.assert_not_called()

    def test_signature_and_conditional_returns(self):
        a = "def f(x):\n    if x:\n        return True\n    else:\n        return False\n"
        self.assertTrue(tool.preserves_returns(a, a.replace("if x:", "if x > 0:")))
        self.assertFalse(tool.preserves_returns(a, a.replace("return False", "pass")))
        self.assertFalse(tool.preserves_returns(a, a.replace("f(x)", "f(y)")))
        self.assertTrue(tool.preserves_returns(a, a.replace("return False", "raise ValueError()")))

    def test_no_flaky_duplicate_or_failing_patches(self):
        with patch.object(line, "deployment", return_value=DIGEST), patch.object(
                line, "generate", return_value=receipt()):
            with patch.object(tool.repair.sandbox, "check") as check:
                self.assertIsNone(self.invoke(attempts=[{"sha256": tool.hashlib.sha256(AFTER.encode()).hexdigest()}])[1])
                check.assert_not_called()
            for outcomes in [[None], [(1, {})], [(0, {}), None], [(0, {}), (1, {})]]:
                with patch.object(tool.repair.sandbox, "check", side_effect=outcomes):
                    self.assertIsNone(self.invoke()[1])


if __name__ == "__main__":
    unittest.main()
