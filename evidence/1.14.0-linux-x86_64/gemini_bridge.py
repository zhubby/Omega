"""Loopback Gemini streamGenerateContent -> llama.cpp Chat for synthetic live checks.
Only the text/function subset used in this acceptance is supported. No canned answers.
"""
import json, sys, traceback, uuid, time
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.request import Request, build_opener, ProxyHandler
from urllib.parse import urlsplit

model = sys.argv[1]
api = 'http://127.0.0.1:' + str(int(sys.argv[2])) + '/v1/chat/completions'
recordings = Path(sys.argv[3])
recordings.mkdir(mode=0o700, exist_ok=False)
def convert(body):
    tools = []
    for group in body.get('tools', []):
        for item in group['functionDeclarations']:
            schema = item.get('parametersJsonSchema',item.get('parameters'))
            if not isinstance(schema,dict): raise ValueError("missing tool schema")
            tools.append(dict(type='function',function=dict(name=item['name'],
                  description=item.get('description',''),parameters=schema)))
    messages = []
    if body.get('systemInstruction'):
        messages.append(dict(role='system',content=''.join(x['text'] for x in body['systemInstruction']['parts'])))
    pending = []
    for msg in body['contents']:
        for part in msg['parts']:
            if 'text' in part:
                messages.append(dict(role='assistant' if msg['role']=='model' else 'user',content=part['text']))
            elif 'functionCall' in part:
                f = part['functionCall']
                cid = f.get('id') or 'call_'+str(len(messages))
                pending.append((f['name'], cid))
                messages.append(dict(role='assistant',tool_calls=[dict(id=cid,type='function',
                      function=dict(name=f['name'],arguments=json.dumps(f['args'],separators=(',',':'))))]))
            elif 'functionResponse' in part:
                f = part['functionResponse']
                name, cid = pending.pop(0)
                if name!=f['name'] or f.get('id',cid)!=cid: raise ValueError("tool result mismatch")
                result=f['response']
                if list(result)==['result'] and isinstance(result['result'],str): result=result['result']
                messages.append(dict(role='tool',tool_call_id=cid, content=result if isinstance(result,str) else json.dumps(result)))
            else: raise ValueError("unsupported Gemini part")
    if pending: raise ValueError("missing result")
    opts=body.get('generationConfig') or {}
    return dict(model=model,messages=messages,tools=tools,stream=False,max_tokens=opts.get('maxOutputTokens',4096),
                temperature=opts.get('temperature',0))
def event(res):
    choice,usage=res['choices'][0],res['usage']
    if choice['finish_reason'] not in ('stop','tool_calls'): raise ValueError('unexpected finish reason')
    msg=choice['message']
    parts=[]
    if msg.get('content'): parts.append(dict(text=msg['content']))
    for c in msg.get('tool_calls',[]):
        f=c['function']
        parts.append(dict(functionCall=dict(name=f['name'],args=json.loads(f['arguments']))))
    if not parts: raise ValueError('empty model output')
    return dict(responseId=res['id'],modelVersion=res['model'],candidates=[dict(index=0,content=dict(role='model',parts=parts),finishReason='STOP')],
                usageMetadata=dict(promptTokenCount=usage['prompt_tokens'],candidatesTokenCount=usage['completion_tokens'],totalTokenCount=usage['total_tokens']))
class Bridge(BaseHTTPRequestHandler):
    def do_POST(self):
        if urlsplit(self.path).path!='/v1beta/models/'+model+':streamGenerateContent':
            self.send_error(404)
            return
        try:
            seq=recordings/(str(time.time_ns())+'-'+uuid.uuid4().hex[:8])
            seq.mkdir()
            raw=self.rfile.read(int(self.headers['Content-Length']))
            (seq/'request.json').write_bytes(raw)
            mapped=json.dumps(convert(json.loads(raw))).encode()
            (seq/'chat-request.json').write_bytes(mapped)
            req=Request(api,data=mapped,headers={'Content-Type':'application/json'})
            with build_opener(ProxyHandler({})).open(req,timeout=85) as r:
                response=r.read()
            (seq/'chat-response.json').write_bytes(response)
            data=('data: '+json.dumps(event(json.loads(response)))+'\n\n').encode()
            (seq/'response.sse').write_bytes(data)
            self.send_response(200)
            self.send_header('Content-Type','text/event-stream')
            self.send_header('Content-Length',str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        except Exception:
            traceback.print_exc()
            self.send_error(502)
ThreadingHTTPServer(('127.0.0.1',int(sys.argv[4])),Bridge).serve_forever()
