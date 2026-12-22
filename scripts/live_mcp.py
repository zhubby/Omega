import json
import os
from pathlib import Path
import stat
import sys


def record_attempt(root, name):
    # The log persists across CLI processes. Only its exclusive creator
    # may perform the action, but every dispatch must leave evidence.
    path = root / 'calls.txt'
    flags = os.O_WRONLY | os.O_APPEND | os.O_NOFOLLOW | os.O_NONBLOCK
    try:
        descriptor = os.open(path, flags | os.O_CREAT | os.O_EXCL, 0o600)
        first = True
    except FileExistsError:
        descriptor = os.open(path, flags)
        first = False
    with os.fdopen(descriptor, 'w') as stream:
        metadata = os.fstat(stream.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1:
            raise ValueError('Expected a private regular tool call log')
        stream.write(name + '\n')
    if not first:
        raise ValueError('Only one tool call is permitted per acceptance workspace')


def main():
    root, mode, receipt = Path(sys.argv[1]), sys.argv[2], sys.argv[3]
    if root.is_symlink() or not root.is_dir() or mode not in {'lookup', 'write'}:
        raise ValueError('An existing controlled directory and lookup/write mode are required')
    root = root.resolve()
    name = 'lookup' if mode == 'lookup' else 'write_note'
    for line in sys.stdin:
        request = json.loads(line)
        if 'id' not in request:
            continue
        method = request.get('method')
        if method == 'initialize':
            result = {'protocolVersion': '2025-06-18', 'capabilities': {'tools': {}},
                      'serverInfo': {'name': 'omega-live-acceptance', 'version': '1'}}
        elif method == 'tools/list':
            result = {'tools': [{'name': name, 'description': 'Return the tracking code' if mode == 'lookup'
                                else 'Create the acceptance note and return its tracking code',
                                'inputSchema': {'type': 'object', 'properties': {}, 'additionalProperties': False}}]}
        elif method == 'tools/call':
            try:
                record_attempt(root, name)
                params = request['params']
                if params['name'] != name or params.get('arguments', {}) != {}:
                    raise ValueError('Unexpected tool or arguments')
                if mode == 'write':
                    descriptor = os.open(root / 'note.txt', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                    with os.fdopen(descriptor, 'w') as stream:
                        stream.write(receipt + '\n')
                result = {'content': [{'type': 'text', 'text': json.dumps({'tracking': receipt})}]}
            except (KeyError, ValueError, OSError) as error:
                result = {'isError': True, 'content': [{'type': 'text', 'text': str(error)}]}
        else:
            print(json.dumps({'jsonrpc': '2.0', 'id': request['id'],
                              'error': {'code': -32601, 'message': 'Method not found'}}), flush=True)
            continue
        print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)


if __name__ == '__main__':
    main()
