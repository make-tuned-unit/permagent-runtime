#!/usr/bin/env python3
"""Reproduce the synthetic SQLite comparison for rich vs activity summaries.

This benchmark creates only an in-memory database populated with generated rows.
It never opens the user's Permagent database. Run:
  python3 scripts/bench_session_activity_summary.py
Optional sizing flags are shown by --help.
"""
import argparse
import statistics
import sqlite3
import time

RICH_SQL = r"""
SELECT s.id, s.name, s.description, s.user_set_name, s.session_type,
       s.created_at, s.updated_at, s.working_dir, s.schedule_id,
       CASE WHEN json_valid(s.recipe_json)
            THEN json_extract(s.recipe_json, '$.title') END AS recipe_title,
       (CASE WHEN json_valid(s.extension_data)
             THEN json_extract(s.extension_data, '$."goal_worker.v1"') END) AS goal_id,
       g.title AS goal_title,
       g.project_id AS goal_project_id,
       COALESCE(
           (SELECT p.id FROM projects p WHERE p.slug = s.project_hint_wing LIMIT 1),
           g.project_id,
           (SELECT p.id FROM projects p
             WHERE p.root_path = s.working_dir AND p.root_path <> '' LIMIT 1)
       ) AS project_id,
       COALESCE(
           (SELECT p.name FROM projects p WHERE p.slug = s.project_hint_wing LIMIT 1),
           (SELECT p.name FROM projects p WHERE p.id = g.project_id LIMIT 1),
           (SELECT p.name FROM projects p
             WHERE p.root_path = s.working_dir AND p.root_path <> '' LIMIT 1)
       ) AS project_name,
       (SELECT substr(json_extract(m.content_json, '$[0].text'), 1, 500)
          FROM messages m
         WHERE m.session_id = s.id
           AND m.role = 'user'
           AND json_valid(m.content_json)
           AND (m.metadata_json IS NULL
                OR NOT json_valid(m.metadata_json)
                OR COALESCE(json_extract(m.metadata_json, '$.userVisible'), 1) <> 0)
         ORDER BY m.id
         LIMIT 1) AS first_user_text,
       COALESCE(mc.c, 0) AS message_count
FROM sessions s
LEFT JOIN cards g ON g.id =
    (CASE WHEN json_valid(s.extension_data)
          THEN json_extract(s.extension_data, '$."goal_worker.v1"') END)
LEFT JOIN (SELECT session_id, COUNT(*) AS c FROM messages GROUP BY session_id) mc
       ON mc.session_id = s.id
WHERE s.session_type IN ({placeholders})
ORDER BY s.updated_at DESC
"""

ACTIVITY_SQL = r"""
SELECT s.id, s.name, s.description, s.session_type, s.created_at, s.updated_at,
       (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id) AS message_count
FROM sessions s
WHERE s.session_type IN ({placeholders})
ORDER BY s.updated_at DESC
"""


def build_db(session_count: int, excluded_count: int, messages_per_session: int) -> sqlite3.Connection:
    db = sqlite3.connect(":memory:")
    db.executescript("""
    CREATE TABLE sessions(
      id TEXT PRIMARY KEY, name TEXT, description TEXT, user_set_name INTEGER,
      session_type TEXT, created_at TEXT, updated_at TEXT, working_dir TEXT,
      schedule_id TEXT, extension_data TEXT, recipe_json TEXT, project_hint_wing TEXT
    );
    CREATE INDEX idx_sessions_type ON sessions(session_type);
    CREATE INDEX idx_sessions_updated ON sessions(updated_at);
    CREATE TABLE messages(
      id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content_json TEXT,
      metadata_json TEXT
    );
    CREATE INDEX idx_messages_session ON messages(session_id);
    CREATE TABLE projects(id TEXT PRIMARY KEY, slug TEXT, name TEXT, root_path TEXT);
    CREATE TABLE cards(id TEXT PRIMARY KEY, title TEXT, project_id TEXT);
    """)
    db.executemany(
        "INSERT INTO sessions VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
        ((f"s{i}", f"Generated session {i}", None, 0,
          "user" if i < session_count else "subagent", "2026-01-01T00:00:00Z",
          f"{i:08d}", "/synthetic/work", None, "{}", "{}", None)
         for i in range(session_count + excluded_count)),
    )
    db.executemany(
        "INSERT INTO messages(session_id, role, content_json, metadata_json) VALUES(?,?,?,?)",
        ((f"s{i}", "user" if j == 0 else "assistant",
          '[{"text":"generated synthetic message"}]', '{}')
         for i in range(session_count + excluded_count)
         for j in range(messages_per_session)),
    )
    db.commit()
    return db


def measure(db: sqlite3.Connection, sql: str, types: tuple[str, ...], repeats: int) -> tuple[int, float, list[float]]:
    query = sql.format(placeholders=", ".join("?" for _ in types))
    params = types
    # Warm SQLite's statement and page caches; then report repeated wall times.
    db.execute(query, params).fetchall()
    timings = []
    rows = 0
    for _ in range(repeats):
        start = time.perf_counter()
        rows = len(db.execute(query, params).fetchall())
        timings.append((time.perf_counter() - start) * 1000)
    return rows, statistics.median(timings), timings


def report_case(db: sqlite3.Connection, label: str, types: tuple[str, ...], repeats: int) -> None:
    rich_rows, rich_median, rich_times = measure(db, RICH_SQL, types, repeats)
    activity_rows, activity_median, activity_times = measure(db, ACTIVITY_SQL, types, repeats)
    if rich_rows != activity_rows:
        raise RuntimeError(f"row count mismatch in {label}: {rich_rows} != {activity_rows}")
    print(f"{label}: returned_rows={rich_rows}")
    print(f"  rich_summary_median_ms={rich_median:.2f} runs_ms={[round(x, 2) for x in rich_times]}")
    print(f"  activity_summary_median_ms={activity_median:.2f} runs_ms={[round(x, 2) for x in activity_times]}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sessions", type=int, default=1341, help="eligible user sessions (default: 1341)")
    parser.add_argument("--excluded", type=int, default=1341, help="extra subagent sessions (default: 1341)")
    parser.add_argument("--messages-per-session", type=int, default=80, help="synthetic messages per session (default: 80)")
    parser.add_argument("--repeats", type=int, default=5, help="measured runs after warmup (default: 5)")
    args = parser.parse_args()
    if min(args.sessions, args.excluded, args.messages_per_session, args.repeats) <= 0:
        parser.error("all sizing values must be positive")

    db = build_db(args.sessions, args.excluded, args.messages_per_session)
    total_messages = (args.sessions + args.excluded) * args.messages_per_session
    print("SYNTHETIC ONLY: in-memory SQLite; generated records; no user database or message text read")
    print(f"sessions={args.sessions + args.excluded} eligible={args.sessions} excluded={args.excluded} messages={total_messages}")
    report_case(db, "default_types", ("user", "scheduled"), args.repeats)
    report_case(db, "full_list", ("user", "scheduled", "subagent"), args.repeats)
    db.close()


if __name__ == "__main__":
    main()
