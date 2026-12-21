import json
import os
from pathlib import Path
import sys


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
                params = request['params']
                if params['name'] != name or params.get('arguments', {}) != {}:
                    raise ValueError('Unexpected tool or arguments')
                if (root / 'calls.txt').exists() or (root / 'calls.txt').is_symlink():
                    raise ValueError('Only one tool call is permitted per acceptance workspace')
                if mode == 'write':
                    descriptor = os.open(root / 'note.txt', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                    with os.fdopen(descriptor, 'w') as stream:
                        stream.write(receipt + '\n')
                descriptor = os.open(root / 'calls.txt', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                with os.fdopen(descriptor, 'w') as stream:
                    stream.write(name + '\n')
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
