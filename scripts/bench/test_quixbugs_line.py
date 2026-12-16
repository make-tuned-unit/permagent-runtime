"""No generation or benchmark code execution. Audit saved line repair records."""
import json
import unittest

if __package__:
    from . import quixbugs_line_audit as audit, quixbugs_line_score as score
else:
    import quixbugs_line_audit as audit
    import quixbugs_line_score as score

FOLDER = score.run.HERE / "results/quixbugs-line-20261215"


class LineStudy(unittest.TestCase):
    def test_reconstruct_saved_replays_and_check_digests(self):
        raw = (FOLDER / "verdicts.jsonl").read_bytes()
        self.assertEqual(audit.compare(raw)["differences"], [])
        for filename in ("audit.json", "audit-3.json"):
            saved = json.loads((FOLDER / filename).read_bytes())
            report = saved.get("report", saved)
            rows = {r["name"]: r for r in map(json.loads, raw.splitlines())}
            for change in report["differences"]:
                rows[change["task"]].update(checks=change["repeat_checks"], control=change["repeat_reference"])
            self.assertEqual(audit.compare(score.encode(rows.values())), report)
            if "incomplete_checks" in saved:
                expected = {(name, "proposal") for name, r in rows.items() if None in r["checks"]}
                expected.update((name, "reference") for name, r in rows.items() if r["control"] is None)
                self.assertEqual({(c["name"], c["kind"]) for c in saved["incomplete_checks"]}, expected)
                for check in saved["incomplete_checks"]:
                    self.assertEqual(check["returncode"], -9)
                    self.assertGreaterEqual(check["wall_s"], 4)
                    if check["kind"] == "proposal":
                        self.assertEqual(check["sha256"], rows[check["name"]]["sha256"])

    def test_audit_rejects_changes_even_when_solve_count_would_match(self):
        raw = (FOLDER / "verdicts.jsonl").read_bytes()
        for name, fields in [
            ("find_in_sorted", dict(control=None)),
            ("levenshtein", dict(control=1)),
            ("levenshtein", dict(control=False)),
            ("find_in_sorted", dict(checks=[0, 0])),
            ("find_in_sorted", dict(checks=[8])),
            ("find_in_sorted", dict(checks=[2], sha256="0" * 64)),
            ("find_in_sorted", dict(checks=[2], patch="different")),
            ("detect_cycle", dict(checks=[0, None])),
            ("detect_cycle", dict(checks=[False, False])),
            ("wrap", dict(tests=5.0)),
        ]:
            with self.subTest(name=name, fields=fields), self.assertRaises(ValueError):
                rows = list(map(json.loads, raw.splitlines()))
                next(r for r in rows if r["name"] == name).update(fields)
                audit.compare(score.encode(rows))
        for altered in [raw.rstrip(), raw.replace(b"\n", b"\r\n"), raw.split(b"\n", 1)[1]]:
            with self.assertRaises(ValueError):
                audit.compare(altered)

    def test_failed_and_missing_receipts(self):
        call = dict(model=score.run.MODEL, provider="ollama", cost_tier="local_free",
                    input_tokens=200, output_tokens=10, cost_usd=0, tool_call_count=0)
        failure = dict(calls=[call], error="timeout", verified=True)
        self.assertFalse(score.accepted(failure))
        self.assertEqual(score.stats([failure], [])["tokens"], 210)
        record = score.stats([failure, dict(error="interrupted")], ["sample"])
        self.assertEqual(record["receipts"], 1)
        self.assertIsNone(record["tokens"])
        self.assertIsNone(record["tokens_per_solve"])
        for override in [dict(provider="other"), dict(model="other"), dict(cost_usd=0.01),
                         dict(tool_call_count=1), dict(input_tokens=-1)]:
            with self.assertRaises(ValueError):
                score.usage(dict(calls=[dict(call, **override)]))

    def test_frozen_recount_and_paired_eligibility(self):
        verdicts = (FOLDER / "verdicts.jsonl").read_bytes()
        summary = score.recount(FOLDER, verdicts)
        self.assertEqual(summary, json.loads((FOLDER / "summary.json").read_bytes()))
        self.assertEqual(summary["direct"]["attempts"], 40)
        self.assertEqual(summary["simulated"]["attempts"], 29)
        self.assertEqual(summary["offline"]["count"], 5)
        routed = set(summary["simulated_routes"])
        self.assertFalse(routed.intersection(summary["offline"]["solved"]))
        for key in ["direct", "simulated"]:
            self.assertFalse(set(summary["incomplete_baselines"]).intersection(summary[key]["solved"]))
        self.assertFalse(routed.intersection(summary["incomplete_baselines"]))

    def test_partial_verdict_rejected(self):
        verdicts = list(map(json.loads, (FOLDER / "verdicts.jsonl").read_bytes().splitlines()))
        with self.assertRaises(ValueError):
            score.recount(FOLDER, score.encode(verdicts[:-1]))
        changed = next(r for r in verdicts if r["checks"])
        changed["checks"] = [0]
        with self.assertRaises(ValueError):
            score.recount(FOLDER, score.encode(verdicts))


if __name__ == "__main__":
    unittest.main()
