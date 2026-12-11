#!/usr/bin/env python3
"""Ask a local Chat model to author a paused recipe, inspect it, and await two real clock fires."""
import argparse
import datetime as dt
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import subprocess
import tempfile
import time

spec = importlib.util.spec_from_file_location('chat',Path(__file__).with_name('forecaster-local-e2e.py'))
chat = importlib.util.module_from_spec(spec)
spec.loader.exec_module(chat)


def main():
    p=argparse.ArgumentParser(description=__doc__)
    for key in ('launcher','daemon','output'):
        p.add_argument('--'+key, required=True, type=Path)
    p.add_argument("--selected-schema", action="store_true", help="Explicit owner-selected create_recipe schema; keeps all stock session extensions.")
    p.add_argument("--empty-extensions", action="store_true", help="Require the model to persist explicit empty execution extensions.")
    args=p.parse_args()
    chat.DEFAULT_DISCOVERY=True
    chat.REQUESTED_CONTEXT=32768
    chat.MODEL_PROVIDER, chat.MODEL='ollama','gemma4:e4b-it-qat'
    if chat.ollama_resident_models():
        raise RuntimeError('inference slot in use')
    receipt={'candidate':chat.sha(args.daemon),'model':chat.MODEL,'passed':False,'fires':[],
             'scope':'Isolated loopback-only daemon; owner uses the session model with default Auto Chat extensions. No real notifications, external integrations or credentials.'}
    receipt['selectedCreateSchema'] = args.selected_schema
    receipt['requiredEmptyExtensions'] = args.empty_extensions
    def save():
        args.output.write_text(json.dumps(receipt,indent=2)+'\n')
    with tempfile.TemporaryDirectory(prefix='permagent-recurring-model-',dir='/private/tmp') as tmp:
        root=Path(tmp);profile=root/'profile';profile.mkdir();project=root/'project';project.mkdir()
        proc,log,base,token,_=chat.start_daemon(args.launcher,profile,root,chat.port())
        def api(path,body=None):
            status,res=chat.request(base,path,token,'GET' if body is None else 'POST',body)
            if status not in (200,201,202,204): raise RuntimeError(f'{path}: HTTP {status}')
            return res
        job_id=None
        try:
            if args.selected_schema:
                api('/config/upsert', {'key':'text_chat_tool_allowlist','value':['create_recipe'],'is_secret':False})
            api('/config/model-route',{'role':'chat','provider':'session','model':'session'})
            row=api('/api/projects',{'name':'Recurring laboratory','slug':'recurring-laboratory','rootPath':str(project)})
            old_ids={x['id'] for x in api('/schedule/list')['jobs']}
            first=(dt.datetime.now(dt.timezone.utc).minute+4)%15
            cron=','.join(str(first+15*i) for i in range(4))+' * * * *'
            prompt=(f'Create one paused automation named Local unit recap. Use the app’s create_recipe tool. '
                    f'If its schema is missing, use extensionmanager__find_tools then extensionmanager__enable_tools. '
                    f'Use this exact five-field cron for every fifteen minutes: {cron}. Use Ollama model {chat.MODEL} for the recipe. '
                    'Write the recipe instructions yourself so each run reads only its prompt, sums the synthetic tray counts 12 and 8, and writes one sentence with the total to its own run history. '
                    'No tools, notifications, files, integrations or external delivery when it runs. Leave it paused for owner review.')
            if args.empty_extensions:
                prompt += (' In create_recipe set the extensions field to an explicit empty JSON array [] so the scheduled runner has no tools. '
                           'Use the settings fields goose_provider and goose_model. The saved recipe must contain extensions: [].')
            sid,_,events,session,surface=chat.one_chat(base,token,row,prompt,profile,required_tools={'create_recipe'})
            authored=chat.conversation_evidence(session)
            receipt['author']={'session':sid,'prompt':prompt,'terminal':events[-1]['type'],'extensions':len(surface['persisted_session_extensions']),
                               'tools':authored['tool_calls'],'answer':authored['assistant_text'],'toolResults':authored['tool_results']}
            jobs=[j for j in api('/schedule/list')['jobs'] if j['id'] not in old_ids]
            if len(jobs)!=1: raise RuntimeError(f'Expected one model-created schedule; found {len(jobs)}')
            job=jobs[0];job_id=job['id'];receipt['jobId']=job_id
            call=next((c for c in reversed(authored['tool_calls']) if c['name'].rsplit('__',1)[-1]=='create_recipe' and {'title','prompt','cron'}.issubset(c['arguments'])),None)
            if not call: raise RuntimeError('The stored Chat session has no model-authored create_recipe call')
            recipe_path=Path(job['source']).resolve()
            if not recipe_path.is_relative_to(root): raise RuntimeError('Recipe is outside the disposable profile')
            raw=recipe_path.read_text();parsed=api('/recipes/parse',{'content':raw})['recipe']
            receipt['beforeApproval']={'paused':job.get('paused'),'requiresApproval':job.get('requires_approval'),'runCount':job.get('run_count'),
                 'cron':job.get('cron'),'recipe':parsed,'sha256':hashlib.sha256(raw.encode()).hexdigest()}
            a=call['arguments'];instruction=a.get('prompt','');settings=parsed.get('settings') or {}
            receipt['routeReview']={'requestedSettings':a.get('settings') or {},'persistedSettings':settings,'inheritedProvider':'ollama','inheritedModel':chat.MODEL}
            if not (job.get('paused') and job.get('requires_approval') and job.get('run_count')==0 and job.get('cron')==cron
                and '12' in instruction and re.search(r'\b8\b',instruction) and instruction == parsed.get('prompt')
                and not any(a.get(k) for k in ('extensions','sub_recipes','retry','worker_persona'))
                and (not args.empty_extensions or parsed.get('extensions') == [])
                and settings.get('goose_provider','ollama')=='ollama' and settings.get('goose_model',chat.MODEL)==chat.MODEL):
                raise RuntimeError('The authored schedule did not meet the requested cadence, local scope, or review conditions')
            api(f'/schedule/{job_id}/unpause',{});receipt['activatedUtc']=dt.datetime.now(dt.timezone.utc).isoformat();save()
            subprocess.run(['ollama','stop',chat.MODEL],capture_output=True,timeout=30)
            print(f'Approved {job_id}, cron {cron}; inference released until its clock fires.',flush=True)
            seen=set();end=time.monotonic()+31*60
            while len(seen)<2 and time.monotonic()<end:
                job=next(j for j in api('/schedule/list')['jobs'] if j['id']==job_id)
                for summary in api(f'/schedule/{job_id}/sessions?limit=4'):
                    sid=summary['id']
                    if sid in seen: continue
                    stored=api('/api/sessions/'+sid);evidence=chat.conversation_evidence(stored)
                    if job.get('currently_running') or not evidence['assistant_text']: continue
                    seen.add(sid);receipt['fires'].append({'session':sid,'createdAt':stored.get('created_at'),'readUtc':dt.datetime.now(dt.timezone.utc).isoformat(),
                        'provider':stored.get('provider_name'),'modelConfig':stored.get('model_config'),'answer':evidence['assistant_text'],'calls':evidence['tool_calls'],'runCount':job.get('run_count'),'lastStatus':job.get('last_status')});save()
                    print('Completed clock occurrence',len(seen),'at',receipt['fires'][-1]['readUtc'],flush=True)
                    subprocess.run(['ollama','stop',chat.MODEL],capture_output=True,timeout=30)
                if len(seen)<2:time.sleep(3)
            if len(seen)!=2:raise RuntimeError('Two real clock fires did not complete')
            api(f'/schedule/{job_id}/pause',{});paused=next(j for j in api('/schedule/list')['jobs'] if j['id']==job_id)
            receipt['pausedAfter']=paused['paused'];receipt['completedCount']=paused['run_count'];receipt['passed']=(paused['paused'] and paused['run_count']==2 and all(
                f['provider']=='ollama' and (f['modelConfig'] or {}).get('model_name')==chat.MODEL and re.search(r'\b20\b|\btwenty\b',f['answer'],re.I) and not f['calls'] for f in receipt['fires']))
        except Exception as error:
            receipt['failure']=f'{type(error).__name__}: {error}'
        finally:
            if job_id:
                try:api(f'/schedule/{job_id}/pause',{})
                except Exception:pass
            chat.stop(proc,log);subprocess.run(['ollama','stop',chat.MODEL],capture_output=True,timeout=30);save()
    return 0 if receipt['passed'] else 1


if __name__=='__main__':
    raise SystemExit(main())
