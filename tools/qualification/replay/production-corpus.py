#!/usr/bin/env python3
"""Run independently decoded pinned cases through the production observer."""
import argparse,json,subprocess,sys,time,uuid
from pathlib import Path
import corpus
p=argparse.ArgumentParser();p.add_argument('--stage',choices=['m2','full'],default='full');p.add_argument('--binary',required=True)
p.add_argument('--typescript', action='store_true', help='compare with the built TypeScript facade in Node')
args=p.parse_args()
if args.typescript and args.stage != 'full':
    p.error('--typescript requires --stage full')
cases=corpus.load();selected=[c for c in cases if args.stage=='full' or c['action'] in ('validate-document','identify-operation','check-dependency-kind')]
requests=''.join(json.dumps(corpus.request(c))+'\n' for c in selected)
start=time.monotonic();run=subprocess.run([args.binary],input=requests,encoding='utf-8',capture_output=True,timeout=120)
observed=[json.loads(line) for line in run.stdout.splitlines()];by_id={r['id']:r for r in observed}
accounting=corpus.reconcile(selected,observed);failures=[]
# Independently check the exact source location for the unpaired member name.
exact_case = 'document/OBI-01.json#/tests/23'
exact_location = {
    'pointer': '/operations/op/input/properties/\udc00',
    'byte_offset': 83, 'line': 1, 'byte_column': 84,
}
for c in selected:
    a = by_id.get(c['id'])
    if a is None or not corpus.judge(c, a):
        failures.append({'id': c['id'], 'expected': c['expected'], 'actual': a})
    elif c['id'] == exact_case and not any(
        f['code'] == 'unpaired-surrogate' and f['location'] == exact_location for f in a['findings']
    ):
        failures.append({'id': c['id'], 'expected': {'location': exact_location}, 'actual': a})
out=corpus.OUT/'corpus'/str(uuid.uuid4());out.mkdir(parents=True)
request_snapshot=corpus.OUT/'corpus'/f'{args.stage}-requests.jsonl'
if request_snapshot.exists():assert request_snapshot.read_text()==requests,'frozen request stream changed'
else:request_snapshot.write_text(requests)
(out/f'{args.stage}-requests.jsonl').write_text(requests, encoding='utf-8')
(out/f'{args.stage}-actual.jsonl').write_text(run.stdout, encoding='utf-8')
report={'evidence':str(out),'stage':args.stage,'total_inventory':len(cases),'selected':len(selected),'observed':len(observed),'passed':len(selected)-len(failures),'accounting_errors':accounting,'failures':failures,'exit_code':run.returncode,'stderr':run.stderr,'elapsed_seconds':time.monotonic()-start}
(out/f'{args.stage}-report.json').write_text(json.dumps(report,indent=2)+'\n')
print(json.dumps({k:v for k,v in report.items() if k not in ('failures','stderr')},indent=2));print(json.dumps([{'id':f['id'],'expected':f['expected'],'outcome':(f['actual'] or {}).get('outcome'),'findings':(f['actual'] or {}).get('findings',[])[:3]} for f in failures[:8]],indent=2))
if run.returncode or failures or accounting:raise SystemExit(1)

if args.typescript:
    replay = Path(__file__).resolve().parent
    typescript = out / 'full-typescript.jsonl'
    with typescript.open('wb') as output:
        subprocess.run(['node', replay / 'node-corpus.mjs', out / 'full-requests.jsonl'],
                       stdout=output, check=True, timeout=120)
    subprocess.run([sys.executable, replay / 'check-corpus-parity.py',
                    '--native', out / 'full-actual.jsonl', '--typescript', typescript],
                   check=True)
