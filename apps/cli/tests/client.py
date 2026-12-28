import json
import select
import sqlite3
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

acp = [sys.argv[1], 'acp']
resume = threading.Event()
release_stalled_response = threading.Event()
requests = []


class Model(BaseHTTPRequestHandler):
    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.requests.append(request)
        last = request['messages'][-1]
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()

        def chunk(delta, reason=None):
            data = dict(id='chat-1', created=1, model='qwen3', object='chat.completion.chunk',
                        choices=[dict(index=0, delta=delta, finish_reason=reason)])
            self.wfile.write(('data: ' + json.dumps(data) + '\n\n').encode())
            self.wfile.flush()

        if last['role'] == 'tool':
            chunk({'content': 'finished'})
            chunk({}, 'stop')
        elif request['model'] == 'fixture-vision':
            chunk({'content': 'image received'})
            chunk({}, 'stop')
        elif last['content'] == 'stall':
            chunk({'content': 'incomplete'})
            release_stalled_response.wait(8)
            return
        elif last['content'] == 'stream':
            chunk({'content': 'first'})
            assert resume.wait(8)
            chunk({'content': 'second'})
            chunk({}, 'stop')
        else:
            path = '../outside' if last['content'] == 'escape' else 'note.txt'
            function = dict(name='read_file', arguments=json.dumps(dict(path=path)))
            if last['content'] == 'extension':
                function = dict(name='ext__fixture__lost', arguments='{}')
            elif last['content'] == 'edit':
                function = dict(name='replace_text', arguments=json.dumps(dict(path=path, old_text='NOTE_CONTENT', new_text='EDITED')))
            elif last['content'] == 'create':
                function = dict(name='create_file', arguments=json.dumps(dict(path='new.txt', text='CREATED')))
            elif last['content'] == 'search':
                function = dict(name='search_text', arguments=json.dumps(dict(query='NOTE_CONTENT', path='note.txt')))
            chunk(dict(tool_calls=[dict(index=0, id='call1', type='function', function=function)]))
            chunk({}, 'tool_calls')
        self.wfile.write(b'data: [DONE]\n\n')


def send(method, params, number=None):
    message = dict(jsonrpc='2.0', method=method, params=params)
    if number is not None:
        message['id'] = number
    write(message)


def write(message):
    process.stdin.write(json.dumps(message).encode() + b'\n')
    process.stdin.flush()


def read():
    assert select.select([process.stdout], [], [], 6)[0], 'timeout waiting for ACP'
    reply = json.loads(process.stdout.readline())
    assert reply['jsonrpc'] == '2.0', reply
    return reply


def until(number):
    updates = []
    while True:
        reply = read()
        if reply.get('id') == number:
            assert 'result' in reply, reply
            return reply['result'], updates
        assert reply['method'] == 'session/update', reply
        updates.append(reply['params']['update'])


def prompt(text, number):
    send('session/prompt', dict(sessionId=session, prompt=[dict(type='text', text=text)]), number)


def check_pagination(expected):
    send('session/events', dict(sessionId=session), 1100)
    assert until(1100)[0] == expected
    for field in ('cursor', 'limit'):
        for value in (-1, 0.5, '1', True, None, 2**64):
            send('session/events', {'sessionId': session, field: value}, 1101)
            error = read()['error']
            assert error['code'] == -32602 and error['data']['code'] == 'INVALID_PARAMS', error


def permission():
    while True:
        message = read()
        if message.get('method') == 'session/request_permission':
            assert message['params']['sessionId'] == session
            return message
        assert message.get('method') == 'session/update', message


server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
server.requests = requests
threading.Thread(target=server.serve_forever, daemon=True).start()
with tempfile.TemporaryDirectory() as folder:
    root = Path(folder).resolve()
    (root / 'note.txt').write_text('NOTE_CONTENT')
    params = dict(cwd=str(root), mcpServers=[])
    trace_path = root / 'timeout.jsonl'
    process = subprocess.Popen([*acp, '--db', str(root / 'timeout.db'),
                                '--trace-file', str(trace_path),
                                '--endpoint', f'http://127.0.0.1:{server.server_port}',
                                '--model-timeout', '1', '--tool-timeout', '2'],
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0, cwd=root)
    try:
        send('initialize', dict(protocolVersion=1), 1)
        until(1)
        send('session/new', params, 2)
        session = until(2)[0]['sessionId']
        prompt('stall', 3)
        assert read()['params']['update']['content']['text'] == 'incomplete'
        failure = read()
        assert failure['id'] == 3 and failure['error']['message'] == 'Model response timed out', failure
        assert failure['error']['code'] == -32009 and failure['error']['data']['code'] == 'MODEL_TIMEOUT'
        send('session/events', dict(sessionId=session), 4)
        assert until(4)[0]['events'] == [{'Started': 'stall'}, {'Ended': {'Failed': 'model timeout'}}]
    finally:
        release_stalled_response.set()
        process.stdin.close()
        process.wait(timeout=5)
        assert process.returncode == 0

    trace = trace_path.read_text()
    for private in (session, str(root), '127.0.0.1', 'stall', 'incomplete'):
        assert private not in trace, private
    entries = [json.loads(line) for line in trace.splitlines()]
    events = {entry['fields']['message']: entry for entry in entries}
    run_id = events['run_opened']['fields']['run_id']
    for name in ('provider_request_started', 'model_request_timed_out', 'run_driver_finished'):
        assert events[name]['span']['run_id'] == run_id, events[name]
    assert events['model_request_timed_out']['fields']['elapsed_ms'] > 0
    assert events['run_driver_finished']['fields']['status'] == 'failed'

    for attempt in range(3):
        process = subprocess.Popen([*acp, '--db', str(root / 'sessions.db'), '--workspace-root', str(root),
                                    '--endpoint', f'http://127.0.0.1:{server.server_port}'],
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0, cwd=root)
        try:
            process.stdin.write(b'{bad json}\n')
            error = read()['error']
            assert error['code'] == -32700 and error['data']['code'] == 'PARSE_ERROR'
            send('session/new', params, 0)
            error = read()['error']
            assert error['code'] == -32600 and error['data']['code'] == 'INVALID_REQUEST'
            send('initialize', dict(protocolVersion=999), 1000)
            error = read()['error']
            assert error['code'] == -32004 and error['data']['code'] == 'PROTOCOL_VERSION_UNSUPPORTED'
            send('initialize', dict(protocolVersion=1, clientCapabilities={}), 1)
            hello, _ = until(1)
            expected = json.loads((Path(__file__).parent / 'fixtures/initialize.json').read_text())
            assert hello['agentInfo']['version']
            expected['agentInfo']['version'] = hello['agentInfo']['version']
            assert hello == expected, hello
            send('unknown/method', {}, 1001)
            error = read()['error']
            assert error['code'] == -32601 and error['data']['code'] == 'METHOD_NOT_FOUND'
            if attempt:
                before = len(requests)
                (root / 'other').mkdir(exist_ok=True)
                send('session/status', dict(sessionId=session, cwd=str(root)), 14)
                restarted_status = until(14)[0]
                assert restarted_status['sessionId'] == session
                assert restarted_status['eventCount'] >= 1
                assert restarted_status['phase'] in ('ready', 'running', 'waiting_approval', 'reconcile')
                send('session/events', dict(sessionId=session, cwd=str(root), cursor=0, limit=1), 15)
                first_page = until(15)[0]
                assert len(first_page['events']) == 1
                send('session/events', dict(sessionId=session, cwd=str(root), cursor=first_page['nextCursor'], limit=128), 16)
                second_page = until(16)[0]
                assert not second_page['hasMore']
                expected_events = first_page['events'] + second_page['events']
                assert len(expected_events) == restarted_status['eventCount'] == second_page['nextCursor']
                boundary = len(completed_events['events'])
                send('session/events', dict(sessionId=session, cwd=str(root), cursor=boundary - 1, limit=2), 1102)
                crossing = until(1102)[0]
                assert crossing['events'] == expected_events[boundary - 1:boundary + 1]
                assert 'Ended' in crossing['events'][0] and 'Started' in crossing['events'][1]
                assert crossing['nextCursor'] == boundary + 1 and crossing['hasMore']
                send('session/events', dict(sessionId=session, cwd=str(root), cursor=len(expected_events)), 1103)
                assert until(1103)[0] == {'events': [], 'nextCursor': len(expected_events), 'hasMore': False}
                send('session/load', dict(params, cwd=str(root / 'other'), sessionId=session), 12)
                assert 'error' in read()
                send('session/load', dict(params, sessionId=session), 9)
                _, history = until(9)
                assert any(item.get('content', {}).get('text') == 'firstsecond' for item in history)
                assert any(item['sessionUpdate'] == 'user_message_chunk' for item in history)
                assert len(requests) == before
                if attempt == 2:
                    assert history[-1].get('status') == 'failed', history[-1]
                prompt('stream', 10)
                until(10)
                assert len(requests[-1]['messages']) > 2
                if attempt == 1:
                    prompt('interrupt', 13)
                    permission()
                    process.kill()
                continue
            send('session/new', dict(params, cwd=str(root.parent)), 11)
            assert 'error' in read()
            send('session/new', params, 2)
            session = until(2)[0]['sessionId']
            send('session/status', dict(sessionId=session), 22)
            status = until(22)[0]
            assert status['sessionId'] == session
            assert status['revision'] == 1 and status['eventCount'] == 0
            assert status['phase'] == 'idle' and not status['terminal']
            send('session/events', dict(sessionId=session, cursor=0, limit=1), 23)
            page = until(23)[0]
            assert page == {'events': [], 'nextCursor': 0, 'hasMore': False}
            check_pagination(page)
            send('session/events', dict(sessionId=session, cursor=0, limit=1), 24)
            assert until(24)[0] == {'events': [], 'nextCursor': 0, 'hasMore': False}
            send('session/events', dict(sessionId=session, cursor=2), 25)
            assert 'error' in read()
            send('session/events', dict(sessionId=session, cursor=0, limit=0), 26)
            assert 'error' in read()
            prompt('stream', 3)
            assert read()['params']['update']['content']['text'] == 'first'
            resume.set()
            result, updates = until(3)
            assert result['stopReason'] == 'end_turn'
            assert [item['content']['text'] for item in updates] == ['second']
            send('session/status', dict(sessionId=session), 17)
            completed_status = until(17)[0]
            assert completed_status['terminal'] and completed_status['phase'] == 'ready'
            assert completed_status['contextReport'] is not None
            assert completed_status['contextReport']['retained_ranges']
            send('session/subtasks', dict(sessionId=session), 19)
            subtasks = until(19)[0]
            assert subtasks['sessionId'] == session
            assert subtasks['root']['children'] == []
            send('session/events', dict(sessionId=session, cursor=0, limit=128), 18)
            completed_events = until(18)[0]
            assert completed_events['events'] and not completed_events['hasMore']
            check_pagination(completed_events)
            for number, action in [(4, 'reject_once'), (5, 'allow_once')]:
                prompt('read', number)
                message = permission()
                option = next(item for item in message['params']['options'] if item['kind'] == action)
                write(dict(jsonrpc='2.0', id=message['id'], result=dict(outcome=dict(outcome='selected', optionId=option['optionId']))))
                result, updates = until(number)
                assert result['stopReason'] == 'end_turn'
                assert ('NOTE_CONTENT' in str(requests[-1]['messages'][-1])) == (number == 5)
                assert any(item['sessionUpdate'] == 'tool_call_update' for item in updates)
                statuses = [item['status'] for item in updates if item['sessionUpdate'] == 'tool_call_update']
                assert statuses == (['in_progress', 'completed'] if number == 5 else ['failed']), statuses
            prompt('escape', 6)
            until(6)
            prompt('edit', 14)
            until(14)
            assert (root / 'note.txt').read_text() == 'NOTE_CONTENT'
            assert not any(item['function']['name'] == 'replace_text' for item in requests[-1]['tools'])
            prompt('cancel', 7)
            pending = permission()
            prompt('stream', 8)
            assert read()['error']['code'] == -32000
            send('session/cancel', dict(sessionId=session))
            assert until(7)[0]['stopReason'] == 'cancelled'
            write(dict(jsonrpc='2.0', id=pending['id'], result=dict(outcome=dict(outcome='selected', optionId='allow'))))
        finally:
            process.stdin.close()
            process.wait(timeout=5)
            assert process.returncode == (-9 if attempt == 1 else 0)

    process = subprocess.Popen([*acp, '--db', str(root / 'writes.db'), '--workspace-root', str(root),
                                '--allow-write', '--endpoint', f'http://127.0.0.1:{server.server_port}'],
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0, cwd=root)
    try:
        send('initialize', dict(protocolVersion=1), 20)
        until(20)
        send('session/new', params, 21)
        session = until(21)[0]['sessionId']
        for number, action in [(22, 'reject'), (23, 'stale'), (24, 'allow')]:
            (root / 'note.txt').write_text('NOTE_CONTENT')
            prompt('edit', number)
            message = permission()
            tool = message['params']['toolCall']
            assert tool['kind'] == 'edit', tool
            assert tool['content'] == [dict(type='diff', path=str(root / 'note.txt'), oldText='NOTE_CONTENT', newText='EDITED')], tool
            assert (root / 'note.txt').read_text() == 'NOTE_CONTENT'
            if action == 'stale':
                (root / 'note.txt').write_text('EXTERNAL_CHANGE')
            write(dict(jsonrpc='2.0', id=message['id'], result=dict(outcome=dict(outcome='selected', optionId='reject' if action == 'reject' else 'allow'))))
            _, updates = until(number)
            assert (root / 'note.txt').read_text() == dict(reject='NOTE_CONTENT', stale='EXTERNAL_CHANGE', allow='EDITED')[action]
            statuses = [item['status'] for item in updates if item['sessionUpdate'] == 'tool_call_update']
            assert statuses[-1] == ('completed' if action == 'allow' else 'failed'), statuses
        prompt('create', 25)
        message = permission()
        assert message['params']['toolCall']['content'][0]['oldText'] is None
        write(dict(jsonrpc='2.0', id=message['id'], result=dict(outcome=dict(outcome='selected', optionId='allow'))))
        until(25)
        assert (root / 'new.txt').read_text() == 'CREATED'
        (root / 'note.txt').write_text('NOTE_CONTENT')
        prompt('search', 26)
        message = permission()
        assert message['params']['toolCall']['kind'] == 'search'
        write(dict(jsonrpc='2.0', id=message['id'], result=dict(outcome=dict(outcome='selected', optionId='allow'))))
        until(26)
        assert 'NOTE_CONTENT' in str(requests[-1]['messages'][-1])
        prompt('edit', 27)
        permission()
        process.kill()
    finally:
        process.stdin.close()
        process.wait(timeout=5)
        assert process.returncode == -9

    recovery_base = [*acp, '--db', str(root / 'writes.db'), '--workspace-root', str(root),
                     '--allow-write', '--endpoint', f'http://127.0.0.1:{server.server_port}']

    def recovery(*arguments, succeeds=True, base=None):
        completed = subprocess.run((base or recovery_base) + ['recovery', *arguments],
                                   capture_output=True, timeout=8)
        assert (completed.returncode == 0) == succeeds, (arguments, completed.stdout, completed.stderr)
        return json.loads(completed.stdout) if succeeds else None

    pending_snapshot = None
    for phase in ['Executing', 'Reconcile']:
        with sqlite3.connect(root / 'writes.db') as db:
            key, body = db.execute('SELECT id, body FROM sessions').fetchone()
            if pending_snapshot is None:
                pending_snapshot = body
            snapshot = json.loads(pending_snapshot)
            snapshot['revision'] = json.loads(body)['revision']
            record = snapshot['runs'][-1]
            ticket = next(iter(record['phase'].values()))
            record['phase'] = {phase: ticket}
            snapshot['revision'] += 1
            body = json.dumps(snapshot)
            db.execute('UPDATE sessions SET revision=?,body=? WHERE id=?', (snapshot['revision'], body, key))
        before = len(requests)
        process = subprocess.Popen([*acp, '--db', str(root / 'writes.db'), '--workspace-root', str(root),
                                    '--endpoint', f'http://127.0.0.1:{server.server_port}'],
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0, cwd=root)
        try:
            send('initialize', dict(protocolVersion=1), 30)
            until(30)
            send('session/status', dict(sessionId=session, cwd=str(root)), 33)
            blocked_status = until(33)[0]
            assert blocked_status['unresolvedWrite'] and blocked_status['phase'].lower() in ('executing', 'reconcile')
            send('session/events', dict(sessionId=session, cwd=str(root), cursor=0, limit=128), 34)
            assert until(34)[0]['events']
            for number in [31, 32]:
                send('session/load', dict(params, sessionId=session), number)
                reply = read()
                assert reply['id'] == number and reply['error']['code'] == -32003, reply
            assert len(requests) == before
            assert (root / 'note.txt').read_text() == 'NOTE_CONTENT'
            # WAL permits recovery inspection while the ACP writer process is
            # still open. The list is a read-only snapshot of the pending run.
            listed = recovery('list')
            assert len(listed) == 1 and listed[0]['sessionId'] == session, listed
        finally:
            process.stdin.close()
            process.wait(timeout=5)
            assert process.returncode == 0
        with sqlite3.connect(root / 'writes.db') as db:
            assert db.execute('SELECT body FROM sessions WHERE id=?', (key,)).fetchone()[0] == body
        listed = recovery('list')
        assert len(listed) == 1 and listed[0]['sessionId'] == session, listed
        selector = ['--session', session, '--cwd', str(root)]
        inspected = recovery('inspect', *selector)
        assert inspected['classification'] == 'before', inspected
        assert inspected['ticket']['prepared'] == dict(path='note.txt', oldText='NOTE_CONTENT', newText='EDITED')
        evidence = root / 'evidence.json'
        evidence.write_text(json.dumps(inspected))
        resolve = ['resolve', *selector, '--evidence', str(evidence)]
        recovery(*resolve, '--outcome', 'unknown', succeeds=False)
        recovery(*resolve, '--outcome', 'success', succeeds=False)
        recovery(*resolve, '--outcome', 'failure', succeeds=False)
        changed = json.loads(json.dumps(inspected))
        changed['ticket']['key'] = 'wrong-ticket'
        evidence.write_text(json.dumps(changed))
        recovery(*resolve, '--outcome', 'failure', '--reason', 'not published', succeeds=False)
        evidence.write_text(json.dumps(inspected))
        (root / 'note.txt').write_text('external edit')
        recovery(*resolve, '--outcome', 'failure', '--reason', 'not published', succeeds=False)
        diverged = recovery('inspect', *selector)
        assert diverged['classification'] == 'diverged'
        evidence.write_text(json.dumps(diverged))
        recovery(*resolve, '--outcome', 'success', succeeds=False)
        recovery(*resolve, '--outcome', 'failure', '--reason', 'unclear', succeeds=False)
        (root / 'note.txt').write_text('NOTE_CONTENT')
        recovery('inspect', *selector, base=recovery_base + ['--model', 'different'], succeeds=False)
        other_root = root / 'other-root'
        other_root.mkdir(exist_ok=True)
        other_base = recovery_base.copy()
        other_base[other_base.index('--workspace-root') + 1] = str(other_root)
        recovery('inspect', *selector, base=other_base, succeeds=False)
        assert recovery('list', base=other_base) == []
        with sqlite3.connect(root / 'writes.db') as db:
            changed_snapshot = json.loads(body)
            changed_snapshot['revision'] += 1
            db.execute('UPDATE sessions SET revision=?,body=? WHERE id=?',
                       (changed_snapshot['revision'], json.dumps(changed_snapshot), key))
        evidence.write_text(json.dumps(inspected))
        recovery(*resolve, '--outcome', 'failure', '--reason', 'not published', succeeds=False)
        with sqlite3.connect(root / 'writes.db') as db:
            db.execute('UPDATE sessions SET revision=?,body=? WHERE id=?', (snapshot['revision'], body, key))
        with sqlite3.connect(root / 'writes.db') as db:
            assert db.execute('SELECT body FROM sessions WHERE id=?', (key,)).fetchone()[0] == body
        if phase == 'Reconcile':
            (root / 'note.txt').write_text('EDITED')
        inspected = recovery('inspect', *selector)
        evidence.write_text(json.dumps(inspected))
        if phase == 'Executing':
            recovery(*resolve, '--outcome', 'failure', '--reason', 'operator verified not published')
        else:
            assert inspected['classification'] == 'after'
            recovery(*resolve, '--outcome', 'success')
        recovery(*resolve, '--outcome', 'success', succeeds=False)
        assert recovery('list') == []
        assert len(requests) == before
        with sqlite3.connect(root / 'writes.db') as db:
            recovered = json.loads(db.execute('SELECT body FROM sessions WHERE id=?', (key,)).fetchone()[0])
            assert recovered['runs'][-1]['phase'] == 'Ready'
            outcome = recovered['runs'][-1]['events'][-1]['ToolResult']['output']
            assert ('Ok' in outcome) == (phase == 'Reconcile'), outcome
        process = subprocess.Popen(recovery_base, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0, cwd=root)
        try:
            send('initialize', dict(protocolVersion=1), 40)
            until(40)
            send('session/load', dict(params, sessionId=session), 41)
            assert until(41)[0] == {}
            assert len(requests) == before
        finally:
            process.stdin.close()
            process.wait(timeout=5)
            assert process.returncode == 0
        (root / 'note.txt').write_text('NOTE_CONTENT')

    (root / 'new.txt').unlink()
    process = subprocess.Popen(recovery_base, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0, cwd=root)
    try:
        send('initialize', dict(protocolVersion=1), 50)
        until(50)
        send('session/load', dict(params, sessionId=session), 51)
        until(51)
        prompt('create', 52)
        permission()
        process.kill()
    finally:
        process.stdin.close()
        process.wait(timeout=5)
        assert process.returncode == -9
    with sqlite3.connect(root / 'writes.db') as db:
        key, body = db.execute('SELECT id,body FROM sessions').fetchone()
    create_snapshot = json.loads(body)
    for published in [False, True]:
        with sqlite3.connect(root / 'writes.db') as db:
            latest = json.loads(db.execute('SELECT body FROM sessions WHERE id=?', (key,)).fetchone()[0])
            seeded = json.loads(json.dumps(create_snapshot))
            seeded['revision'] = latest['revision'] + 1
            ticket = seeded['runs'][-1]['phase']['Waiting']
            seeded['runs'][-1]['phase'] = {'Executing': ticket}
            db.execute('UPDATE sessions SET revision=?,body=? WHERE id=?', (seeded['revision'], json.dumps(seeded), key))
        before = len(requests)
        if published:
            (root / 'new.txt').write_text('CREATED')
        inspected = recovery('inspect', *selector)
        assert inspected['classification'] == ('after' if published else 'before')
        assert inspected['ticket']['prepared']['oldText'] is None
        assert inspected['current']['state'] == ('text' if published else 'missing')
        evidence.write_text(json.dumps(inspected))
        (root / 'new.txt').write_bytes(b'\xff\x00')
        unavailable = recovery('inspect', *selector)
        assert unavailable['classification'] == 'unavailable'
        evidence.write_text(json.dumps(unavailable))
        recovery(*resolve, '--outcome', 'success', succeeds=False)
        recovery(*resolve, '--outcome', 'failure', '--reason', 'unclear', succeeds=False)
        (root / 'new.txt').unlink()
        (root / 'new.txt').symlink_to(root / 'note.txt')
        assert recovery('inspect', *selector)['classification'] == 'unavailable'
        (root / 'new.txt').unlink()
        if published:
            (root / 'new.txt').write_text('CREATED')
        evidence.write_text(json.dumps(inspected))
        if published:
            recovery(*resolve, '--outcome', 'success')
            assert (root / 'new.txt').read_text() == 'CREATED'
        else:
            recovery(*resolve, '--outcome', 'failure', '--reason', 'no file published')
            assert not (root / 'new.txt').exists()
        assert len(requests) == before

    # An interrupted extension call stays unresolved. Offline inspection must
    # neither restart the extension nor trust a different manifest.
    starts = root / 'starts'
    extension = root / 'extension.json'
    extension.write_text(json.dumps(dict(extensions=[dict(
        namespace='fixture', program=sys.executable,
        args=['-c', 'import sys; open(sys.argv[1], "a").write("start\\n"); sys.stdin.readline()', str(starts)],
        tools=[dict(name='lost', schema={'type': 'object'})])])))
    external_base = [*acp, '--db', str(root / 'external.db'), '--extensions', str(extension),
                     '--endpoint', f'http://127.0.0.1:{server.server_port}']
    process = subprocess.Popen(external_base, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               bufsize=0, cwd=root)
    try:
        send('initialize', dict(protocolVersion=1), 60)
        until(60)
        send('session/new', params, 61)
        session = until(61)[0]['sessionId']
        prompt('extension', 62)
        req = permission()
        write(dict(jsonrpc='2.0', id=req['id'], result=dict(outcome=dict(outcome='selected', optionId='allow'))))
        while True:
            response = read()
            if response.get('id') == 62:
                assert response['error']['code'] == -32003, response
                break
            assert response['method'] == 'session/update'
    finally:
        process.stdin.close()
        process.wait(timeout=5)
    selector = ['--session', session, '--cwd', str(root)]
    base = external_base + ['--workspace-root', str(root)]
    inspected = recovery('inspect', *selector, base=base)
    assert inspected['classification'] == 'external'
    evidence.write_text(json.dumps(inspected))
    original = extension.read_bytes()
    extension.write_bytes(original + b' ')
    recovery('inspect', *selector, base=base, succeeds=False)
    extension.write_bytes(original)
    resolve = ['resolve', *selector, '--evidence', str(evidence), '--outcome', 'failure']
    recovery(*resolve, base=base, succeeds=False)
    recovery(*resolve, '--reason', 'fixture exited without mutation', base=base)
    recovery(*resolve, '--reason', 'stale', base=base, succeeds=False)
    assert starts.read_text().splitlines() == ['start']

    # Exercise the ACP subcommand against two independent operator profiles.
    vision = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    vision.requests = []
    threading.Thread(target=vision.serve_forever, daemon=True).start()
    catalog = root / 'models.json'
    catalog.write_text(json.dumps({
        name: dict(endpoint=f'http://127.0.0.1:{provider.server_port}', protocol='chat',
                   model='fixture-' + name, vision=name == 'vision', context_window=32768, max_tokens=1024)
        for name, provider in [('text', server), ('vision', vision)]
    }))
    process = subprocess.Popen([*acp, '--db', str(root / 'catalog.db'), '--workspace-root', str(root),
                                '--allow-write', '--models-file', str(catalog), '--profile', 'vision'],
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0, cwd=root)
    try:
        before = len(requests)
        send('initialize', dict(protocolVersion=1), 70)
        assert until(70)[0]['agentCapabilities']['promptCapabilities']['image']
        send('model/list', {}, 71)
        profiles = until(71)[0]
        assert [(p['id'], p['vision']) for p in profiles] == [('text', False), ('vision', True)]
        assert all(p['available'] and 'endpoint' not in p for p in profiles)
        send('session/new', params, 72)
        session = until(72)[0]['sessionId']
        send('session/set_model', dict(sessionId=session, modelId='text'), 73)
        assert until(73)[0] == dict(modelId='text')
        png = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg=='
        image_prompt = dict(sessionId=session, prompt=[dict(type='text', text='检查'),
                            dict(type='image', mimeType='image/png', data=png), dict(type='text', text='截图')])
        send('session/prompt', image_prompt, 74)
        assert read()['error']['code'] == -32602
        assert len(requests) == before and not vision.requests

        note = root / 'note.txt'
        note.write_text('NOTE_CONTENT')
        prompt('edit', 75)
        pending = permission()
        send('session/set_model', dict(sessionId=session, modelId='vision'), 76)
        assert read()['error']['code'] == -32000
        assert note.read_text() == 'NOTE_CONTENT'
        write(dict(jsonrpc='2.0', id=pending['id'], result=dict(outcome=dict(outcome='selected', optionId='allow'))))
        assert until(75)[0]['stopReason'] == 'end_turn'
        assert note.read_text() == 'EDITED'
        assert [r['model'] for r in requests[before:]] == ['fixture-text', 'fixture-text']
        assert not vision.requests
        note.write_text('NOTE_CONTENT')  # A replay of the approved edit would be observable.

        send('session/set_model', dict(sessionId=session, modelId='vision'), 77)
        assert until(77)[0] == dict(modelId='vision')
        send('session/prompt', image_prompt, 78)
        result, updates = until(78)
        assert result['stopReason'] == 'end_turn'
        assert [u['content']['text'] for u in updates] == ['image received']
        assert len(vision.requests) == 1 and vision.requests[0]['model'] == 'fixture-vision'
        history = vision.requests[0]['messages']
        assert sum(m['role'] == 'tool' for m in history) == 1, history
        parts = history[-1]['content']
        assert [p['type'] for p in parts] == ['text', 'image_url', 'text'], parts
        assert parts[0]['text'] == '检查' and parts[2]['text'].strip() == '截图'
        assert parts[1]['image_url']['url'] == 'data:image/png;base64,' + png
        send('session/set_model', dict(sessionId=session, modelId='text'), 79)
        assert read()['error']['code'] == -32602
        assert note.read_text() == 'NOTE_CONTENT' and len(requests) == before + 2 and len(vision.requests) == 1
    finally:
        process.stdin.close()
        process.wait(timeout=5)
        vision.shutdown()
        vision.server_close()
        assert process.returncode == 0
