#!/usr/bin/env python3
"""Small held-out checks: 6 task families, 2 variants, 2 seeded runs each."""
import argparse
import json
import pathlib
import statistics
import time
from worker import support


def cases():
    result = []
    def add(family, name, task, fields, expected):
        def check(value, remaining):
            return None if value == expected else 'Output does not satisfy the task contract; re-read the source and rules.'
        result.append((family, name, task, fields, check))
    for old, new in [('generated_tokens', 'completion_tokens'), ('timeout_ms', 'deadline_ms')]:
        source = f'{{"{old}": 12, "note": "keep {old}", "nested": {{"{old}": 8}}}}'
        expected = {new: 12, 'note': 'keep '+old, 'nested': {new: 8}}
        add('code_edit', old, 'Rename only JSON object keys named '+old+' to '+new+
            ' at every nesting level. Preserve string values and numbers. Return the entire transformed JSON as a string in content. Source:\n'+source,
            {'content': 'string'}, {'content': json.dumps(expected)})
        # JSON whitespace is not semantically meaningful.
        family, name, task, fields, _ = result[-1]
        def check(value, remaining, expected=expected):
            try: return None if json.loads(value['content']) == expected else 'Only matching object keys may change; preserve all values.'
            except ValueError: return 'content must contain valid JSON.'
        result[-1] = (family, name, task, fields, check)
    add('extraction', 'explicit', 'Extract owner, due_date and ticket. Missing values are empty strings. Do not infer. Source: Ticket CORE-17 is assigned to Priya. Due date is 2026-12-18. Omar reviews it.',
        {'owner':'string','due_date':'string','ticket':'string'}, {'owner':'Priya','due_date':'2026-12-18','ticket':'CORE-17'})
    add('extraction', 'missing', 'Extract owner, due_date and ticket. Missing values are empty strings. Do not infer dates or owners. Source: Ticket CLI-28 needs review tomorrow; no owner has been assigned.',
        {'owner':'string','due_date':'string','ticket':'string'}, {'owner':'','due_date':'','ticket':'CLI-28'})
    add('normalization', 'stable', 'Trim whitespace, lowercase, remove empty strings and duplicates preserving FIRST occurrence order. Return items. Input: [" Beta ", "ALPHA", "beta", "", " gamma ", "alpha"]',
        {'items':'string[]'}, {'items':['beta','alpha','gamma']})
    add('normalization', 'case', 'Trim whitespace, lowercase, remove empty strings and duplicates preserving FIRST occurrence order. Return items. Input: [" ZED ", " ", "zed", "two words", " TWO WORDS ", "alpha"]',
        {'items':'string[]'}, {'items':['zed','two words','alpha']})
    add('triage', 'primary_failure', 'Return primary_error and action. Ignore warnings and later consequences. Use the exact error text after ERROR. Action is fix_code for a NameError, retry_network for a connection error. Log:\nWARN cache miss\nERROR NameError: name total is not defined\nERROR build aborted',
        {'primary_error':'string','action':'string'}, {'primary_error':'NameError: name total is not defined','action':'fix_code'})
    add('triage', 'network', 'Return primary_error and action. Ignore warnings and later consequences. Use the exact error text after ERROR. Action is fix_code for a NameError, retry_network for a connection error. Log:\nWARN deprecated flag\nERROR ConnectionError: peer unavailable\nERROR fetch aborted',
        {'primary_error':'string','action':'string'}, {'primary_error':'ConnectionError: peer unavailable','action':'retry_network'})
    add('summary', 'decisions', 'Make an extractive summary of DECISIONS only. Return selected source sentences verbatim, in source order, in items. Exclude proposals, questions and deferred matters. Source:\n1. Decision: Ship the parser fix on Friday.\n2. Proposal: Rewrite the UI.\n3. Decision: Keep the existing API.\n4. Question: Can we remove caching?',
        {'items':'string[]'}, {'items':['Decision: Ship the parser fix on Friday.','Decision: Keep the existing API.']})
    add('summary', 'no_decision', 'Make an extractive summary of DECISIONS only. Return selected source sentences verbatim, in source order, in items. Exclude proposals, questions and deferred matters. Do not invent decisions. Source:\n1. Proposal: Upgrade the parser.\n2. Question: Is the migration safe?\n3. Deferred: Choose a launch date.',
        {'items':'string[]'}, {'items':[]})
    add('planning', 'dependencies', 'Return step IDs in executable dependency order. Include each ID exactly once. No additional steps. A: deploy, requires C. B: implement, requires D. C: test, requires B. D: read spec, no dependencies.',
        {'steps':'string[]'}, {'steps':['D','B','C','A']})
    add('planning', 'independent', 'Return step IDs in executable dependency order. Include each ID exactly once. Break ties alphabetically among currently runnable IDs. C requires A and B. B has no dependencies. A has no dependencies. D requires C.',
        {'steps':'string[]'}, {'steps':['A','B','C','D']})
    return result


def main():
    p=argparse.ArgumentParser();p.add_argument('--output',type=pathlib.Path,required=True);args=p.parse_args()
    args.output.mkdir(parents=True,exist_ok=True)
    rows=[];start=time.monotonic()
    for seed in [11,29]:
        for family,name,task,fields,check in cases():
            if family == 'code_edit':
                instruction, source = task.split('Source:\n', 1)
                out=support(instruction,fields,check,seed=seed,kind='json_key_rename',source_json=source)
            else:
                out=support(task,fields,check,seed=seed,kind=family)
            row={'family':family,'case':name,'seed':seed,**out};rows.append(row)
            (args.output/'results.json').write_text(json.dumps(rows,indent=2))
            print(f"{family}/{name} seed={seed}: {out['status']} {out['seconds']}s ({len(out['attempts'])} calls)",flush=True)
    families={}
    for family in sorted({r['family'] for r in rows}):
        group=[r for r in rows if r['family']==family]
        families[family]={'passed':sum(r['status']=='validated' for r in group),'total':len(group),
                          'first_pass':sum(r['status']=='validated' and len(r['attempts'])==1 for r in group),
                          'median_seconds':round(statistics.median(r['seconds'] for r in group),3)}
    summary={'families':families,'elapsed_seconds':round(time.monotonic()-start,3),
             'calls':sum(len(r['attempts']) for r in rows),'paid_api_cost_usd':0}
    (args.output/'summary.json').write_text(json.dumps(summary,indent=2));print(json.dumps(summary,indent=2))

if __name__=='__main__':main()
