import hashlib,json,sys
from pathlib import Path
E=Path(__file__).resolve().parent
s=json.loads((E/'summary.json').read_text())
assert s['format']=='omega-r1-linux-evidence-v1'
assert s['target']=={'system':'Linux','machine':'x86_64','label':'linux-x86_64'}
assert s['model']['id']=='qwen3-0.6b-7f403014'
assert s['trials']==36 and set(s['summary'])=={'omega','pi'}
assert all(v['trials']==18 for v in s['summary'].values())
reports=[]
for name,digest in s['reports'].items():
 p=E/name
 assert p.is_file() and hashlib.sha256(p.read_bytes()).hexdigest()==digest
 d=json.loads(p.read_text()); assert d['format']=='omega-compare-v1' and len(d['results'])==6
 reports.extend(d['results'])
assert len(reports)==36
assert {r['side'] for r in reports}=={'omega','pi'}
assert {r['scenario'] for r in reports}=={'single','cross-file','large-file','project-rules','targeted-test','rejection'}
assert all(r['provider_usage']['requests']>=2 and r['scope_ok'] for r in reports)
assert hashlib.sha256((E/'aggregate.json').read_bytes()).hexdigest()==s['aggregate_sha256']
print('R1 evidence consistent. 36 paired live trials, 18 per client. Failed content remains counted.')
