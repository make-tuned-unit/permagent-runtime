#!/usr/bin/env python3
"""New cases evaluated only after selecting support profiles; no prompt tuning here."""
import json
import pathlib
import sys
from worker import support

CASES = [
 ('json_key_rename', 'Rename JSON key oldName to field_name recursively, preserving all values.',
  {'content':'string'}, {'field_name':3,'rows':[{'field_name':4,'note':'oldName'}]},
  '{"oldName":3,"rows":[{"oldName":4,"note":"oldName"}]}'),
 ('extraction', 'Extract owner, due_date, ticket. Use empty strings for missing fields; do not infer. Source: Ticket DATA-93 is assigned to Sam. Lee will review it. Due date: 2027-01-07.',
  {'owner':'string','due_date':'string','ticket':'string'}, {'owner':'Sam','due_date':'2027-01-07','ticket':'DATA-93'}, None),
 ('normalization', 'Trim, lowercase, remove empty strings and duplicates, preserving first occurrence order. Return items. Input: [" Kiwi ", "PEAR", "kiwi", " ", "lime", "pear"]',
  {'items':'string[]'}, {'items':['kiwi','pear','lime']}, None),
 ('triage', 'Return primary_error and action. Copy the first ERROR text without its prefix. NameError maps to fix_code; ConnectionError maps to retry_network. Log:\nWARN old setting\nERROR NameError: buffer is missing\nERROR task stopped',
  {'primary_error':'string','action':'string'}, {'primary_error':'NameError: buffer is missing','action':'fix_code'}, None),
 ('summary', 'Extract DECISIONS only. Return source sentences verbatim in source order in items, excluding numbering. Source:\n1. Proposal: Add export.\n2. Decision: Freeze the schema.\n3. Deferred: Pick a color.\n4. Decision: Retain backups.',
  {'items':'string[]'}, {'items':['Decision: Freeze the schema.','Decision: Retain backups.']}, None),
 ('planning', 'Return step IDs in dependency order. test requires build. publish requires test. build requires spec. spec has no dependencies. Break ties alphabetically.',
  {'steps':'string[]'}, {'steps':['spec','build','test','publish']}, None),
]

out=pathlib.Path(sys.argv[1]);out.mkdir(parents=True,exist_ok=True);rows=[]
for seed in [71,83]:
 for kind,task,fields,expected,source in CASES:
  def check(value, remaining, expected=expected, kind=kind):
   if kind=='json_key_rename':
    try:value=json.loads(value['content'])
    except ValueError:return 'Invalid JSON content'
   return None if value==expected else 'Result violates the supplied source or task rules.'
  result=support(task,fields,check,kind=kind,source_json=source,seed=seed)
  rows.append({'kind':kind,'seed':seed,**result});(out/'results.json').write_text(json.dumps(rows,indent=2))
  print(kind,seed,result['status'],result['seconds'],flush=True)
print('Passed',sum(r['status']=='validated' for r in rows),'/',len(rows))
