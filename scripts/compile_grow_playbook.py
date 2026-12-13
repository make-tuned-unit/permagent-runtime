#!/usr/bin/env python3
"""Compile the Grow evidence playbook's plays into playbook.json.

    python3 -I scripts/compile_grow_playbook.py            # write
    python3 -I scripts/compile_grow_playbook.py --check    # fail if stale

Reads docs/research/GROW_EVIDENCE_PLAYBOOK_2026-11-09.md:

* Part B: the ```yaml play records (75 of them);
* Part E: the source tables (key -> title, date, URL, grade).

and writes crates/goose/src/growth/playbook.json, which
crates/goose/src/growth/playbook.rs loads with include_str!. No network, no
third-party packages: the records use a small, regular YAML subset (block
records of scalars, flow maps and flow lists), parsed here by hand because the
standard library has no YAML reader.

Derived fields (computed here, so the Rust side stays a plain loader):

* gradeLetter / effortClass: the leading letter of `grade` / `effort`;
* buckets: which of the diagnosis's buckets a play serves (area -> bucket,
  with the research plays mapped by what their trigger names);
* signals: the A.1 signal names and A.2/A.3 gate and rule ids the trigger
  mentions, for trigger relevance when a review selects plays;
* sources: the Part E keys the play's evidence cites, in order.
"""

import json
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
DOC = ROOT / "docs" / "research" / "GROW_EVIDENCE_PLAYBOOK_2026-11-09.md"
OUT = ROOT / "crates" / "goose" / "src" / "growth" / "playbook.json"
REVIEWED_AT = "2026-11-09"

AREA_BUCKETS = {
    "measurement": ["measurement"],
    "conversion": ["conversion"],
    "ux": ["conversion"],
    "performance": ["conversion"],
    "retention": ["retention"],
    "acquisition": ["traffic"],
}
# Research plays are diagnostic: they serve whichever bucket their trigger is
# about. Spelled out rather than guessed from prose.
RESEARCH_BUCKETS = {
    "QUAL-SESSION-REPLAY": ["conversion", "traffic"],
    "QUAL-USABILITY-5": ["conversion", "traffic"],
    "QUAL-EXIT-SURVEY": ["conversion"],
    "QUAL-CUSTOMER-INTERVIEWS": ["conversion", "retention"],
    "QUAL-PMF-SURVEY": ["retention"],
    "QUAL-FIRST-IMPRESSION-TEST": ["conversion"],
}
# Plays whose trigger spans two buckets.
EXTRA_BUCKETS = {
    "RET-COHORT-BY-SOURCE": ["traffic"],
    "ACQ-MESSAGE-MATCH": ["conversion"],
}

SIGNALS = [
    "human_sessions_28d", "bot_share", "sessions_trend", "bounce_rate", "entry_share",
    "source_mix", "direct_share", "ai_referral_share", "conv_events_defined", "conv_rate",
    "funnel", "top_leak", "abs_loss", "identified_users", "activation_rate", "retention",
    "device", "mobile", "cwv", "lcp", "inp", "cls", "js_error", "rage_click", "dead_click",
    "form_error", "search_zero_result_rate", "not_found_rate", "failed_payment", "landing page",
    "checkout", "signup", "pricing", "price", "cohort", "country", "web_vital", "404",
]
GATE_RE = re.compile(r"\b(G[1-7]|R[0-7])\b")


class ParseError(Exception):
    pass


# ── Flow-style YAML ─────────────────────────────────────────────────────────


class Flow:
    """Recursive-descent reader for `{k: v, ...}` / `[a, b]` / scalars."""

    def __init__(self, text):
        self.s = text
        self.i = 0

    def ws(self):
        while self.i < len(self.s) and self.s[self.i] in " \t":
            self.i += 1

    def value(self, stops):
        self.ws()
        if self.i >= len(self.s):
            raise ParseError(f"unexpected end in {self.s!r}")
        c = self.s[self.i]
        if c == "{":
            return self.mapping()
        if c == "[":
            return self.sequence()
        if c == '"':
            return self.double()
        if c == "'":
            return self.single()
        return self.plain(stops)

    def mapping(self):
        self.i += 1
        out = {}
        while True:
            self.ws()
            if self.s[self.i] == "}":
                self.i += 1
                return out
            colon = self.s.index(":", self.i)
            key = self.s[self.i:colon].strip()
            self.i = colon + 1
            out[key] = self.value(",}")
            self.ws()
            if self.s[self.i] == ",":
                self.i += 1
            elif self.s[self.i] != "}":
                raise ParseError(f"expected , or }} at {self.i} in {self.s!r}")

    def sequence(self):
        self.i += 1
        out = []
        while True:
            self.ws()
            if self.s[self.i] == "]":
                self.i += 1
                return out
            out.append(self.value(",]"))
            self.ws()
            if self.s[self.i] == ",":
                self.i += 1
            elif self.s[self.i] != "]":
                raise ParseError(f"expected , or ] at {self.i} in {self.s!r}")

    def double(self):
        self.i += 1
        out = []
        while True:
            c = self.s[self.i]
            if c == "\\":
                nxt = self.s[self.i + 1]
                out.append({"n": "\n", "t": "\t", '"': '"', "\\": "\\"}.get(nxt, nxt))
                self.i += 2
                continue
            if c == '"':
                self.i += 1
                return "".join(out)
            out.append(c)
            self.i += 1

    def single(self):
        self.i += 1
        out = []
        while True:
            c = self.s[self.i]
            if c == "'":
                if self.s[self.i + 1 : self.i + 2] == "'":
                    out.append("'")
                    self.i += 2
                    continue
                self.i += 1
                return "".join(out)
            out.append(c)
            self.i += 1

    def plain(self, stops):
        start = self.i
        while self.i < len(self.s) and self.s[self.i] not in stops:
            self.i += 1
        return self.s[start:self.i].strip()


def scalar(raw):
    """A block-context value: quoted, flow collection or plain to end of line."""
    raw = raw.strip()
    if not raw:
        return None
    if raw[0] in "{[\"'":
        f = Flow(raw)
        v = f.value("")
        rest = raw[f.i :].strip()
        if rest and not rest.startswith("#"):
            raise ParseError(f"trailing text after value: {raw!r}")
        return v
    # Plain scalar; a ` #` starts a comment.
    return re.split(r"\s+#", raw, maxsplit=1)[0].strip()


# ── Block records ───────────────────────────────────────────────────────────


def parse_records(block):
    records = []
    current = None
    key = None
    for lineno, line in enumerate(block.splitlines(), 1):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if line.startswith("- "):
            current = {}
            records.append(current)
            line = "  " + line[2:]
        if current is None:
            raise ParseError(f"line {lineno}: text before the first record: {line!r}")
        indent = len(line) - len(line.lstrip(" "))
        body = line.strip()
        if indent == 2:
            m = re.match(r"([a-z_]+):(.*)$", body)
            if not m:
                raise ParseError(f"line {lineno}: expected `key: value`: {line!r}")
            key = m.group(1)
            value = scalar(m.group(2))
            current[key] = [] if value is None else value
        elif indent >= 4 and body.startswith("- "):
            if key is None or not isinstance(current.get(key), list):
                raise ParseError(f"line {lineno}: list item without a list key: {line!r}")
            current[key].append(scalar(body[2:]))
        else:
            raise ParseError(f"line {lineno}: unexpected indentation: {line!r}")
    return records


# ── Part E sources ──────────────────────────────────────────────────────────


def parse_sources(text):
    sources = {}
    for line in text.splitlines():
        if not line.startswith("| SRC-"):
            continue
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if len(cells) < 6:
            continue
        key, title, date, url, ver, grade = cells[:6]
        urls = re.findall(r"https?://[^\s;)]+", url)
        sources[key] = {
            "title": title,
            "date": date,
            "urls": urls,
            "verified": ver,
            "grade": grade,
        }
    return sources


# ── Normalisation ───────────────────────────────────────────────────────────


def as_list(v):
    if v is None:
        return []
    if isinstance(v, list):
        return v
    return [v]


def leading_letter(raw, allowed):
    m = re.match(r"\s*([A-Za-z])", str(raw or ""))
    if m and m.group(1).upper() in allowed:
        return m.group(1).upper()
    return None


def buckets_for(play):
    pid = play["id"]
    if pid in RESEARCH_BUCKETS:
        out = list(RESEARCH_BUCKETS[pid])
    else:
        out = list(AREA_BUCKETS.get(play.get("area", ""), []))
    for extra in EXTRA_BUCKETS.get(pid, []):
        if extra not in out:
            out.append(extra)
    if not out:
        raise ParseError(f"{pid}: no bucket for area {play.get('area')!r}")
    return out


def signals_for(trigger):
    low = trigger.lower()
    found = [s for s in SIGNALS if s in low]
    for gate in GATE_RE.findall(trigger):
        if gate not in found:
            found.append(gate)
    return found


def measure_of(raw):
    raw = raw if isinstance(raw, dict) else {}
    guardrails = []
    for key in ("guardrail", "guardrails"):
        for g in as_list(raw.get(key)):
            if g and str(g).lower() != "none":
                guardrails.append(str(g))
    out = {
        "primary": raw.get("primary"),
        "guardrails": guardrails,
        "method": raw.get("method"),
    }
    for key, camel in (("min_duration", "minDuration"), ("min_sample", "minSample")):
        if raw.get(key):
            out[camel] = raw[key]
    return out


def evidence_of(raw):
    out = []
    for item in as_list(raw):
        if not isinstance(item, dict):
            continue
        out.append(
            {
                "claim": item.get("claim", ""),
                "sources": [s for s in as_list(item.get("src")) if s],
                "date": item.get("date"),
                "grade": item.get("grade"),
            }
        )
    return out


def compile_playbook():
    text = DOC.read_text(encoding="utf-8")
    part_b = text.split("## Part B", 1)[1].split("## Part C", 1)[0]
    part_e = text.split("## Part E", 1)[1]
    blocks = re.findall(r"```yaml\n(.*?)```", part_b, flags=re.S)
    raw = [r for block in blocks for r in parse_records(block)]
    sources = parse_sources(part_e)

    plays = []
    seen = set()
    for r in raw:
        pid = r.get("id")
        if not pid or pid in seen:
            raise ParseError(f"missing or duplicate id: {pid!r}")
        seen.add(pid)
        evidence = evidence_of(r.get("evidence"))
        cited = []
        for ev in evidence:
            for s in ev["sources"]:
                if s not in cited and s in sources:
                    cited.append(s)
        play = {
            "id": pid,
            "area": r.get("area"),
            "stage": r.get("stage"),
            "title": r.get("title"),
            "trigger": r.get("trigger", ""),
            "thresholdBasis": r.get("threshold_basis"),
            "hypothesis": r.get("hypothesis", ""),
            "intervention": [str(x) for x in as_list(r.get("intervention"))],
            "evidence": evidence,
            "grade": str(r.get("grade", "")),
            "gradeLetter": leading_letter(r.get("grade"), "ABCD"),
            "expectedImpact": r.get("expected_impact", ""),
            "effort": str(r.get("effort", "")),
            "effortClass": leading_letter(r.get("effort"), "SML"),
            "measure": measure_of(r.get("measure")),
            "notWhen": [str(x) for x in as_list(r.get("not_when"))],
            "buckets": None,
            "signals": signals_for(r.get("trigger", "")),
            "sources": cited,
        }
        play["buckets"] = buckets_for(play)
        if not play["title"] or not play["gradeLetter"] or not play["effortClass"]:
            raise ParseError(f"{pid}: title, grade and effort are required")
        plays.append(play)

    used = sorted({s for p in plays for s in p["sources"]})
    return {
        "version": 1,
        "source": str(DOC.relative_to(ROOT)),
        "reviewedAt": REVIEWED_AT,
        "plays": plays,
        "sources": {k: sources[k] for k in used},
    }


def main():
    book = compile_playbook()
    rendered = json.dumps(book, indent=1, ensure_ascii=False) + "\n"
    if "--check" in sys.argv:
        current = OUT.read_text(encoding="utf-8") if OUT.exists() else ""
        if current != rendered:
            print(f"{OUT} is stale: re-run {pathlib.Path(__file__).name}", file=sys.stderr)
            return 1
        print(f"{OUT.name} is current ({len(book['plays'])} plays)")
        return 0
    OUT.write_text(rendered, encoding="utf-8")
    print(f"wrote {OUT} ({len(book['plays'])} plays, {len(book['sources'])} sources)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
