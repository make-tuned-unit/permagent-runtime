"""Example acceptance check for this fixture, not a general factual verifier."""
import json
import sys
value = json.load(sys.stdin)
if value != {'owner': 'Priya', 'due_date': '2026-12-18', 'ticket': 'CORE-17'}:
    sys.stderr.write('Extract only the explicitly assigned owner, exact date, and ticket ID.\n')
    sys.exit(1)
