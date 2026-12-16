"""Offline harness benchmark fixtures. No daemon, credentials or model calls."""

import io
import json
import sqlite3
import tempfile
import unittest
from argparse import Namespace
from contextlib import redirect_stdout
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import harness_bench as bench
else:
    import harness_bench as bench


class HarnessBenchTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.results = self.root / "results"
        self.args = Namespace(task="lookup", project="fixture", label="baseline",
                              worker="permagent", session="chat")
        self.replace(bench, "RESULTS_DIR", str(self.results))
        self.replace(bench, "APP_DB", str(self.root / "synthetic.sqlite"))
        self.replace(bench, "HOME", str(self.root))
        self.api = self.replace(bench, "api")
        self.replace(bench.time, "sleep", side_effect=AssertionError("unexpected poll"))
        clock = self.replace(bench, "datetime")
        clock.now.return_value = datetime(2026, 1, 1, tzinfo=timezone.utc)
        db = sqlite3.connect(bench.APP_DB)
        self.addCleanup(db.close)
        db.executescript("""
            CREATE TABLE cards(id, metadata_json);
            CREATE TABLE sessions(id, accumulated_input_tokens, accumulated_output_tokens,
                                  accumulated_cache_read_tokens, accumulated_cache_write_tokens);
            CREATE TABLE messages(session_id);
            INSERT INTO sessions VALUES ('attempt', 10, 7, 4, 3), ('other', 99, 88, 77, 66);
            INSERT INTO messages VALUES ('attempt'), ('attempt'), ('other');
        """)
        self.db = db

    def replace(self, *args, **kwargs):
        replacement = patch.object(*args, **kwargs)
        self.addCleanup(replacement.stop)
        return replacement.start()

    def record(self, card_id, receipt, **meta):
        self.db.execute("INSERT INTO cards VALUES (?, ?)", (
            card_id, json.dumps(dict(meta, execution_receipt=receipt))))
        self.db.commit()
        self.api.side_effect = [[{"slug": "fixture", "id": "project"}], {"id": card_id}, {}]
        with redirect_stdout(io.StringIO()):
            bench.cmd_run(self.args)

    def rows(self):
        return [json.loads(path.read_text()) for path in self.results.glob("*.json")]

    def test_daemon_terminal_states_are_recorded_without_another_poll(self):
        for state in ("timeout", "stale_worker", "blocked", "failed", "completed", "timed_out"):
            with self.subTest(state=state):
                self.record(state, {"state": state, "session_id": "attempt"})
                self.assertIn(state, {r["state"] for r in self.rows()})

    def test_usage_belongs_to_the_terminal_attempt(self):
        self.record("one", {"state": "failed", "worker_key": "permagent",
                            "session_id": "attempt", "attempt": 2},
                    worker_key="other-worker", worker_session_id="other")
        row, = self.rows()
        self.assertEqual(row["worker_session"], "attempt")
        self.assertEqual(row["worker"], "permagent")
        self.assertEqual(row["attempt"], 2)
        self.assertEqual(row["usage"]["output_tokens"], 7)
        self.assertEqual(row["usage"]["messages"], 2)

    def test_concurrent_runs_do_not_reuse_targets_or_replace_prior_results(self):
        for card_id in ("one", "two"):
            self.record(card_id, {"state": "completed"}, worker_session_id="attempt")
        rows = self.rows()
        self.assertEqual({r["card_id"] for r in rows}, {"one", "two"})
        self.assertEqual(len({r["nonce"] for r in rows}), 2)
        self.assertTrue(all(r["usage"]["output_tokens"] == 7 for r in rows))
        for (_, body), row in zip([c.args for c in self.api.call_args_list[1::3]],
                                  sorted(rows, key=lambda r: r["card_id"])):
            target = body["metadataJson"]["completion_checks"][0]["path"]
            self.assertIn(row["nonce"], target)
            self.assertIn(target, body["description"])

    def test_model_label_is_data_and_never_a_directory(self):
        self.args.label = "permagent/haiku-4.5"
        self.record("one", {"state": "blocked"})
        row, = self.rows()
        self.assertEqual(row["label"], self.args.label)
        self.assertEqual(row["usage"], {"harvest": "worker-session-missing"})

    def transcript(self, suffix, name, *messages):
        project = self.root / ".claude" / "projects" / f"-repo-worktrees-{suffix}"
        project.mkdir(parents=True, exist_ok=True)
        with (project / f"{name}.jsonl").open("w") as stream:
            for message in messages:
                print(json.dumps({"type": "assistant", "message": message}), file=stream)

    def test_claude_durable_session_id_and_repeated_message_usage(self):
        # Fragmented assistant responses repeat the usage counters for
        # one message. A similar session ending in 10 must not match 1.
        first = {"id": "m1", "usage": {"input_tokens": 10, "output_tokens": 2,
                                      "cache_read_input_tokens": 30}}
        tool = {"type": "tool_use", "id": "tool1"}
        final = dict(first, usage=dict(first["usage"], output_tokens=5), content=[tool])
        self.transcript("20261214-1", "correct", first, final, final,
                        {"id": "m2", "usage": {"input_tokens": 7, "output_tokens": 1}})
        self.transcript("20261214-10", "wrong", {"usage": {"output_tokens": 999}})
        self.record("one", {"state": "completed", "session_id": "20261214_1",
                            "worker_key": "claude_code"})
        row, = self.rows()
        self.assertEqual(row["usage"], {
            "harvest": "cli-transcript", "turns": 2, "tool_calls": 1,
            "input_tokens": 17, "output_tokens": 6, "cache_creation": 0,
            "cache_read": 30, "billed_input": 47,
        })

    def test_ambiguous_transcripts_are_not_selected_by_modification_time(self):
        for name in ("older", "newer"):
            self.transcript("cli-test", name, {"usage": {"output_tokens": 1}})
        self.assertEqual(bench.harvest_cli("cli-test"),
                         {"harvest": "cli-transcript-ambiguous"})

    def test_unmeasured_usage_is_distinct_from_zero_tokens(self):
        self.db.execute("INSERT INTO sessions VALUES ('unmeasured', NULL, NULL, NULL, NULL)")
        self.db.execute("INSERT INTO sessions VALUES ('zero', 0, 0, 0, 0)")
        self.db.commit()
        self.assertNotIn("billed_input", bench.harvest_internal("unmeasured"))
        self.assertEqual(bench.harvest_internal("zero")["billed_input"], 0)
        self.transcript("cli-empty", "unmeasured", {"id": "m1"})
        self.assertNotIn("billed_input", bench.harvest_cli("cli-empty"))

    def test_missing_input_or_output_counters_never_become_zero(self):
        self.db.execute("INSERT INTO sessions VALUES ('partial', NULL, 42, 0, 0)")
        self.db.commit()
        self.assertNotIn("billed_input", bench.harvest_internal("partial"))
        for i, usage in enumerate([{"input_tokens": 4}, {"output_tokens": 6},
                                   {"input_tokens": 0, "output_tokens": -1}, "bad"]):
            session = f"cli-incomplete-{i}"
            self.transcript(session, "partial", {"usage": usage})
            self.assertEqual(bench.harvest_cli(session), {"harvest": "cli-usage-incomplete"})

    def test_partial_transcript_does_not_report_partial_spend(self):
        self.transcript("cli-test", "partial", {"usage": {"input_tokens": 10}})
        path, = self.root.rglob("*.jsonl")
        with path.open("a") as stream:
            stream.write('{"type":"assistant"')
        self.assertEqual(bench.harvest_cli("cli-test"), {"harvest": "cli-usage-incomplete"})

    def test_report_counts_failed_checks_and_separates_messages_from_tools(self):
        self.record("one", {"state": "completed", "session_id": "attempt"},
                    dispatch_evidence={"verdict": {"status": "fail"}})
        row, = self.rows()
        self.assertEqual(row["outcome"], "failed")
        self.assertEqual(row["state"], "completed")
        output = io.StringIO()
        with redirect_stdout(output):
            bench.cmd_report(None)
        header, _, data = output.getvalue().splitlines()[:3]
        fields = dict(zip(header.split("|"), data.split("|")))
        self.assertEqual(fields[" outcome "], " failed ")
        self.assertEqual(fields[" tools "], " — ")
        self.assertEqual(fields[" messages "], " 2 ")


if __name__ == "__main__":
    unittest.main()
