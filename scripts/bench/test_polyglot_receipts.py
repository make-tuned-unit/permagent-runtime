"""Portable checks for the published study, including internally rehashed mutations."""
import json
from pathlib import Path
import shutil
import tempfile
import unittest

if __package__:
    from . import polyglot_receipts as receipts
else:
    import polyglot_receipts as receipts


STUDY = Path(__file__).with_name("results") / "polyglot-python-20261214"


class Receipts(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.first = shutil.copytree(STUDY, Path(temp.name) / "study")
        self.second = self.first / "repair"

    def edit(self, folder, name, field, value):
        path = folder / name
        rows = list(map(json.loads, path.read_bytes().splitlines()))
        rows[0][field] = value
        path.write_text("".join(json.dumps(r) + "\n" for r in rows))
        summary = folder / "summary.json"
        report = json.loads(summary.read_bytes())
        report["files"][name] = receipts.digest(path)
        summary.write_text(json.dumps(report))

    def test_totals(self):
        counts = receipts.audit(self.first, self.second)
        self.assertEqual(counts["full"]["tokens"], 174718)
        self.assertEqual(counts["compact"]["tokens"], 77079)
        self.assertEqual(counts["compact_with_repair"]["calls"], 68)
        self.assertEqual(counts["compact_with_repair"]["tokens"], 179565)
        self.assertEqual(len(counts["compact_with_repair"]["repeated_tasks"]), 14)
        self.assertEqual(counts["compact_with_repair"]["repeated_tokens"], 45144)

    def test_inflated_verdict(self):
        self.edit(self.first, "verdicts.jsonl", "passed", True)
        with self.assertRaisesRegex(ValueError, "Inconsistent verdict"):
            receipts.audit(self.first)

    def test_different_request(self):
        self.edit(self.first, "answers.jsonl", "prompt_sha256", "a" * 64)
        with self.assertRaisesRegex(ValueError, "Different user prompts"):
            receipts.audit(self.first)

    def test_undercount(self):
        self.edit(self.second, "verdicts.jsonl", "input_tokens", 1)
        with self.assertRaisesRegex(ValueError, "input_tokens"):
            receipts.audit(self.first, self.second)

    def test_unrelated_repair(self):
        self.edit(self.second, "answers.jsonl", "first_source_sha256", "e" * 64)
        with self.assertRaisesRegex(ValueError, "Wrong original source"):
            receipts.audit(self.first, self.second)


if __name__ == "__main__":
    unittest.main()
