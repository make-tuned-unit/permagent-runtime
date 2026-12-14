#!/usr/bin/env python3
"""Inert stdio index for the paired revision-3 discovery integration test."""

import json
import uuid
from pathlib import Path

import homeserver_mcp
from integration_schema import DEFS, schema, validate

assert schema()["revision"] == 3, "expected HomeServer schema revision 3"
LOG = Path(__file__).resolve().parents[1] / "calls.jsonl"


def row(cid, title, display, res, codec, year=2016, kind="movie"):
    return {
        "candidate_id": cid,
        "provider": "stub-index",
        "title": title,
        "display_name": display,
        "kind": kind,
        "year": year,
        "season": None,
        "episode": None,
        "claimed_resolution": res,
        "claimed_codec": codec,
        "size_bytes": 1,
        "seeders": 1,
        "leechers": 0,
        "published_date": "2026-01-01",
        "reviewed_edition_id": None,
        "acquisition_authorized": False,
    }


ROWS = [
    row("1" * 64, "Arrival", "Arrival.2016.2160p.UHD.HDR.HEVC", 2160, "hevc"),
    row("2" * 64, "Arrival", "Arrival.2016.1080p.BluRay.x264", 1080, "h264"),
    row(
        "3" * 64,
        "https://index.invalid/fixture",
        "Unexpected provider text",
        2160,
        "hevc",
    ),
]


def fixture_api(path, body, key=None):
    name = path.removeprefix("/tools/media.")
    args = body["arguments"]
    with LOG.open("a") as log:
        record = {
            "name": name,
            "arguments": args,
            "session": body["conversation_id"],
            "idempotency_key": key,
        }
        log.write(json.dumps(record) + "\n")
    validate(args, DEFS[name][1])
    if name == "search_releases":
        return {
            "ok": True,
            "result": {
                "status": "ready",
                "results": ROWS,
                "attribution": [],
                "untrusted_provider_data": True,
                "observed_at": "2026-12-12T00:00:00Z",
            },
        }
    if name == "request":
        chosen = [r for r in ROWS if r["candidate_id"] == args.get("candidate_id")]
        if not chosen:
            return {"ok": False, "error": {"code": "unknown_candidate"}}
        job = {
            "id": str(uuid.uuid4()),
            "title": args["title"],
            "kind": args.get("kind", "movie"),
            "quality": {},
            "state": "awaiting_authorization",
            "created_at": 0,
            "updated_at": 0,
            "presentation": {
                "message": "Held for commissioning.",
                "transfer_percent": None,
            },
        }
        job["candidate_id"] = chosen[0]["candidate_id"]
        return {"ok": True, "result": {"job": job, "duplicate": False}}
    return {"ok": False, "error": {"code": "not_in_fixture"}}


# The real adapter handles MCP framing, schemas, session metadata and job binding.
# Its only gateway transport is replaced before the first request.
homeserver_mcp.api = fixture_api
homeserver_mcp.main()
