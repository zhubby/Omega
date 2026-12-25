import json,hashlib,sys
from pathlib import Path
root=Path(__file__).parent
files=sorted(root.glob('*.json'))
files=[p for p in files if p.name not in {'aggregate.json'}]
rows=[]
for p in files:
 try:
  d=json.loads(p.read_text())
 except Exception: continue
 if d.get('format')!='omega-compare-v1': continue
 rows.append((p,d))
if len(rows)!=6:
 raise SystemExit(f'expected 6 scenario reports, have {len(rows)}')
all_results=[r for _,d in rows for r in d['results']]
assert len(all_results)==36
for r in all_results:
 assert r['side'] in {'omega','pi'} and r['trial'] in {1,2,3}
assert {r['scenario'] for r in all_results}=={'single','cross-file','large-file','project-rules','targeted-test','rejection'}
summary={}
for side in ('omega','pi'):
 runs=[r for r in all_results if r['side']==side]
 summary[side]={'trials':len(runs),'passed':sum(r['passed'] for r in runs),'failures':{},'by_scenario':{}}
 for r in runs:
  name=r['scenario']; x=summary[side]['by_scenario'].setdefault(name,{'trials':0,'passed':0,'failures':{}});x['trials']+=1;x['passed']+=int(r['passed'])
  if not r['passed']:
   k=r.get('failure','unknown');x['failures'][k]=x['failures'].get(k,0)+1;summary[side]['failures'][k]=summary[side]['failures'].get(k,0)+1
out={'format':'omega-compare-r1-evidence-v1','scope':'Linux x86_64, same local Qwen3 model, Omega 1.14.0 distribution binary versus Pi 1.10.0, six paired scenarios, three trials per side','model':'qwen3-0.6b-7f403014','model_sha256':'7f4030143c1c477224c5434f8272c662a8b042079a0a584f0a27a1684fe2e1fa','provider':'llama.cpp local loopback, temperature 0, seed 42','clients':rows[0][1]['clients'],'budget':rows[0][1]['budget'],'trials':36,'results_sha256':{p.name:hashlib.sha256(p.read_bytes()).hexdigest() for p,_ in rows},'summary':summary,'unpaired':rows[0][1].get('unpaired',{}),'limitations':['recovery and long-context remain unpaired','results measure this model, task set and budget only','failed attempts remain in denominator and are not converted to passes']}
(root/'aggregate.json').write_text(json.dumps(out,ensure_ascii=False,indent=2)+'\n')
print(json.dumps(out,ensure_ascii=False,indent=2))
