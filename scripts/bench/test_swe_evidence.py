"""Offline tests use synthetic reports. No local archive is required."""
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import swe_evidence as swe
else:
    import swe_evidence as swe


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.name = "r44-parity-c2"
        self.directory = self.root / self.name
        self.verdicts = self.directory / "verdicts"
        self.verdicts.mkdir(parents=True)
        (self.root / "archive").mkdir()
        self.fixtures = {}
        for field, value in (("ROOT", self.root), ("PINS", {}), ("core", lambda: self.fixtures)):
            changed = patch.object(swe, field, value)
            changed.start()
            self.addCleanup(changed.stop)
        self.tasks, self.audited, self.archived = [], [], {}
        self.models = ["deepseek-flash"]
        (self.directory / "tasklist.txt").write_text("a\nb\n")
        for key, solved, cost in (("a", True, 0.25), ("b", False, 0.5)):
            outcome = "resolved" if solved else "unresolved"
            oracle = "pass" if solved else "fail"
            self.fixtures[key] = dict(image=key, base_commit="b"*40, FAIL_TO_PASS=["f"], PASS_TO_PASS=["p"])
            self.tasks.append(dict(
                task_id=key, solved=solved, landed_resolved=solved, seed_commit="a"*40,
                category="swe-bench", cost_usd=cost, cost_estimated=False, ledger_rows=1,
                oracle=oracle, oracle_exit=int(not solved), harness_timed_out=False,
                oracle_timed_out=False, infra_reason=None, best_of=1, attempts_dispatched=1,
                provenance=dict(returned_models=self.models, pipeline_mode="single_owner")))
            self.audited.append(dict(task_id=key, cost_usd=cost, solved=solved, returned_models=self.models))
            self.archived[key] = dict(cost_usd=cost, solved=solved, verdict=[outcome],
                                      network_fetches=[], oracle=oracle)
            data = b"diff --git a/foo b/foo\r\n" if solved else b""
            (self.verdicts / f"{key}-1.patch").write_bytes(data)
            (self.verdicts / f"{key}-1.json").write_text(json.dumps(dict(
                instance_id=key, image=key, seed_commit="a"*40, run_dir=f"dschat-{key}-1",
                outcome=outcome, patch_bytes=len(data), patch_applied=solved,
                f2p_passed=int(solved), f2p_total=1, p2p_passed=int(solved), p2p_total=1,
                reason=None if solved else "the agent produced no change")))
        self.summary = dict(total=2, attempted=2, not_run=0, provider_refused=0, solved=1,
                            resolved_landed=1, pass_rate=0.5, any_cost_unknown=False,
                            any_estimated=False, total_cost_usd=0.75, dollars_per_solved=0.75)
        self.states = [["settled", 2, 0.75]]
        self.write()

    def write(self):
        def save(path, **fields):
            data = json.dumps(fields).encode()
            path.write_bytes(data)
            return swe.sha(data)

        tier = dict(model="deepseek-chat", provider="custom_deepseek", pinned_packs=True,
                    tasks=self.tasks, summary=self.summary)
        source = dict(provider=tier["provider"], requested_model=tier["model"],
                      returned_models=self.models, pipeline_mode="single_owner")
        report = save(self.directory / "report.json", tiers=[tier], run_id="first", generated_at="now",
                      provenance=dict(permagent_bin_sha256="c"*64, tiers=[source]))
        receipt = save(self.directory / "completion-receipt.json", run_id=self.name, exit_code=0,
                       binary_sha256="c"*64, evaluator_sha256="d"*64, tasks=["a", "b"])
        audit = save(self.directory / "independent-arm-audit.json", audit_passed=True, errors=[],
                     tasks=2, solved=1, recorded_spend_usd=0.75, dollars_per_solved=0.75,
                     settled_calls=2, governor_states=self.states, per_task=self.audited,
                     evidence_hashes={"report.json": report, "completion-receipt.json": receipt})
        archive = save(self.root / "archive" / f"{self.name}.json", arm=self.name,
                       tasks=self.archived, summary=self.summary)
        manifest = "".join(f"{swe.sha(f.read_bytes())}  {f.name}\n" for f in sorted(self.verdicts.iterdir()))
        swe.PINS[self.name] = (audit, archive, swe.sha(manifest.encode()))

    def run_arm(self):
        return swe.evaluate(self.root, self.name)

    def test_export_preserves_bytes_and_charges_no_change_failure(self):
        evidence, files = self.run_arm()
        arm, = evidence["arms"]
        self.assertEqual((arm["solved"], arm["attempted"], arm["empty_predictions"]), (1, 2, 1))
        self.assertEqual(arm["failed_cost_usd"], 0.5)
        self.assertEqual(arm["cost_per_solved_usd"], 0.75)
        self.assertNotIn("paired", evidence)
        data = files[f"{self.name}.predictions.jsonl"]
        predictions = [json.loads(line) for line in data.splitlines()]
        self.assertEqual(predictions[0]["model_patch"].encode(), (self.verdicts / "a-1.patch").read_bytes())
        self.assertEqual(predictions[1]["model_patch"], "")
        self.assertEqual(set(predictions[1]), {"model_name_or_path", "instance_id", "model_patch"})
        swe.export(files)
        path = self.root / f"target/credibility/swe/{self.name}.predictions.jsonl"
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        with patch.object(swe, "C2_EXPORT_SHA", swe.sha(json.dumps(arm, sort_keys=True).encode())):
            self.assertEqual(swe.verify_export(), evidence)
            path.write_bytes(data[:-1])
            with self.assertRaisesRegex(ValueError, "predictions hash"):
                swe.verify_export()

    def test_missing_empty_prediction_is_still_missing(self):
        (self.verdicts / "b-1.patch").unlink()
        with self.assertRaisesRegex(ValueError, "one verdict"):
            self.run_arm()

    def test_same_length_patch_tamper(self):
        path = self.verdicts / "a-1.patch"
        path.write_bytes(path.read_bytes().replace(b"foo", b"bar"))
        with self.assertRaisesRegex(ValueError, "hash mismatch"):
            self.run_arm()

    def test_duplicate_instance_rejected(self):
        self.tasks[1]["task_id"] = "a"
        self.write()
        with self.assertRaisesRegex(ValueError, "duplicate"):
            self.run_arm()

    def test_reject_fetch(self):
        self.archived["b"]["network_fetches"] = ["example"]
        self.write()
        with self.assertRaisesRegex(ValueError, "network fetch"):
            self.run_arm()

    def test_unknown_call(self):
        self.states.append(["unknown", 1, None])
        self.write()
        with self.assertRaisesRegex(ValueError, "unsettled calls"):
            self.run_arm()

    def test_summary_cannot_drop_failed_cost(self):
        self.summary["total_cost_usd"] = 0.25
        self.write()
        with self.assertRaisesRegex(ValueError, "spend mismatch"):
            self.run_arm()

    def test_estimated_cost(self):
        self.tasks[1]["cost_estimated"] = True
        self.write()
        with self.assertRaisesRegex(ValueError, "invalid cost"):
            self.run_arm()

    def test_image_mismatch(self):
        self.fixtures["a"]["image"] = "changed"
        with self.assertRaisesRegex(ValueError, "provenance mismatch"):
            self.run_arm()

    def test_disagreeing_test_totals(self):
        self.fixtures["a"]["FAIL_TO_PASS"].append("extra")
        with self.assertRaisesRegex(ValueError, "test count mismatch"):
            self.run_arm()

    def test_report_changed_since_audit(self):
        (self.directory / "report.json").write_text("{}")
        with self.assertRaisesRegex(ValueError, "hash mismatch"):
            self.run_arm()

    def test_same_run_cannot_be_paired(self):
        arm, data = swe.validate_arm(self.root, self.name, self.fixtures)
        with self.assertRaisesRegex(ValueError, "incomparable"):
            swe.package([(arm, data), (arm, data)], "pair")

    def test_pair_counts_same_instances_once(self):
        arm, data = swe.validate_arm(self.root, self.name, self.fixtures)
        other = dict(arm, arm="r44-parity-e", run_id="second",
                     tasks=[dict(t, solved=not t["solved"]) for t in arm["tasks"]])
        evidence, _ = swe.package([(arm, data), (other, data)], "pair")
        self.assertEqual(evidence["paired"], dict(both=0, c2_only=1, e_only=1, neither=0))

    def test_wilson(self):
        lower, upper = swe.wilson(22, 30)
        self.assertAlmostEqual(lower, 0.55552, places=5)
        self.assertAlmostEqual(upper, 0.85817, places=5)


if __name__ == "__main__":
    unittest.main()
