"""Synthetic ledgers only. Never opens the operator's profile."""
from contextlib import closing
import datetime as dt
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest

from usage import summarize


END = dt.datetime(2026, 12, 14, 10, tzinfo=dt.timezone.utc)


class TestUsage(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "ledger #1.db"

    def test_read_only_never_creates_a_missing_database(self):
        with self.assertRaises(sqlite3.OperationalError):
            summarize(self.path, 1, END)
        self.assertFalse(self.path.exists())

    def test_window_disjoint_scopes_and_token_denominator(self):
        with closing(sqlite3.connect(self.path)) as db:
            db.executescript("""
                CREATE TABLE sessions(id, parent_session_id, recipe_json);
                INSERT INTO sessions VALUES ('root',NULL,'{"title":"Permagent Coding Harness"}'),
                    ('child','root',NULL), ('other',NULL,'broken');
                CREATE TABLE cost_ledger(call_id INTEGER PRIMARY KEY, provider, model, ts, session_id, parent_session_id, goal_id,
                    input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                    cost_usd, cache_write_cost, cache_read_cost, is_estimated, timing_json, call_purpose);
            """)
            def add(session, goal=None, hours=1, reads=80, reason="first_call"):
                ts = (END - dt.timedelta(hours=hours)).isoformat()
                detail = json.dumps({"cache_break": {"reason": reason}})
                db.execute("INSERT INTO cost_ledger VALUES (NULL,'anthropic','fixture',?,?,NULL,?,100,20,?,10,1,0.2,0.1,1,?,'planning')",
                           (ts, session, goal, reads, detail))
            add("root", hours=24)
            add("child", reason="prefix_intact")
            add("root", hours=23.5)
            add("child", goal="only-once")
            add("other", reads=120, reason="never print arbitrary stored values")
            add("root", hours=25)
            add("root", hours=0)
            db.commit()
        before = self.path.read_bytes()
        report = summarize(self.path, 1, END)
        self.assertEqual(before, self.path.read_bytes())
        self.assertNotIn("never print", json.dumps(report))
        scopes = report["scopes"]
        self.assertEqual(scopes["coding"]["calls"], 3)
        self.assertEqual(scopes["coding"]["purposes"]["planning"]["calls"], 3)
        self.assertEqual(scopes["coding"]["anthropic_gaps_5m_to_1h"], 1)
        self.assertEqual(scopes["coding"]["anthropic_followups"], 1)
        self.assertEqual(scopes["coding"]["read_fraction"], 0.8)
        self.assertAlmostEqual(scopes["coding"]["prefix"]["first_call"]["write_usd"], 0.4)
        self.assertNotIn("models", scopes["coding"])
        detailed = summarize(self.path, 1, END, by_model=True)["scopes"]
        self.assertEqual(len(detailed["coding"]["models"]), 1)
        route = detailed["coding"]["models"][0]
        self.assertEqual(route["model"], "fixture")
        self.assertEqual(route["calls"], 3)
        self.assertEqual(route["cost_usd"], scopes["coding"]["cost_usd"])
        self.assertEqual(detailed["goal"]["models"][0]["calls"], 1)
        self.assertAlmostEqual(scopes["coding"]["write_cost_fraction"], 0.2)
        self.assertEqual(scopes["goal"]["calls"], 1)
        self.assertEqual(scopes["other"]["estimated_calls"], 1)
        self.assertIsNone(scopes["other"]["read_fraction"])


if __name__ == "__main__":
    unittest.main()
