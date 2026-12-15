"""Replay the local Council acceptance criteria without calling a model."""
import runpy
import unittest
from pathlib import Path

checks = runpy.run_path(str(Path(__file__).with_name("council-approved.py")))["rehearsal_checks"]


class CouncilRehearsal(unittest.TestCase):
    def setUp(self):
        title = "Run a clean-profile restore"
        self.actions = [{"title": title, "status": "open", "projectMatched": True}]
        self.report = {
            "markdown": "The backup is untested.\\nVERDICT: ACT — Rehearse the restore.",
            "actions": [{"title": title, "description": "Confirm the restored data is readable."}],
        }

    def test_accepts_one_grounded_recommendation(self):
        self.assertTrue(all(checks(self.report, self.actions).values()))

    def test_requires_a_single_matching_saved_action(self):
        for saved in ([], self.actions * 2, [dict(self.actions[0], projectMatched=False)],
                      [dict(self.actions[0], status="closed")], [dict(self.actions[0], title="Changed")]):
            self.assertFalse(checks(self.report, saved)["singleOpenProjectAction"])

    def test_restore_must_be_in_the_action_itself(self):
        self.actions[0]["title"] = self.report["actions"][0]["title"] = "Execute Rehearsal A"
        self.report["actions"][0]["description"] = "Ask the team to proceed."
        self.assertFalse(checks(self.report, self.actions)["restoreInAction"])

    def test_flags_unsubstantiated_commands_in_either_surface(self):
        for line in ("**Command for Verification:** review project/log.txt", "./run-rehearsal.sh"):
            report = dict(self.report, markdown=self.report["markdown"] + "\\n" + line)
            self.assertFalse(checks(report, self.actions)["noUnsupportedCommandBlock"])
        self.report["actions"][0]["description"] = "Execute project/check.sh"
        self.assertFalse(checks(self.report, self.actions)["noUnsupportedCommandBlock"])


if __name__ == "__main__":
    unittest.main()
