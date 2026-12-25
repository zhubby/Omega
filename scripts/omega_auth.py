"""Local OAuth 2.0 authorization code + PKCE helper for trusted Omega hosts."""
import argparse
import base64
import fcntl
import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import secrets
import tempfile
import time
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlencode, urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener
import webbrowser


class Revoked(ValueError):
    pass


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def validate(cfg):
    required = {'authorization_endpoint', 'token_endpoint', 'resource', 'client_id', 'scope'}
    if (not isinstance(cfg, dict) or not required <= cfg.keys()
            or cfg.keys() - required - {'revocation_endpoint', 'send_resource'}
            or not isinstance(cfg.get('send_resource', False), bool)):
        raise ValueError('invalid issuer settings')
    for name in cfg.keys() - {'send_resource'}:
        value = cfg[name]
        if not isinstance(value, str) or not value.strip() or not value.isprintable():
            raise ValueError('invalid issuer setting')
        if name.endswith('_endpoint') or name == 'resource':
            url = urlsplit(value)
            if (url.scheme != 'https' or not url.hostname or url.username is not None
                    or url.query or url.fragment or '\\' in value or ' ' in value
                    or (name != 'resource' and url.netloc != urlsplit(cfg['token_endpoint']).netloc)):
                raise ValueError('expected HTTPS and one issuer origin')


def post(url, fields, revoke=False):
    req = Request(url, data=urlencode(fields).encode(), headers={'Accept': 'application/json'})
    try:
        with build_opener(NoRedirect).open(req, timeout=20) as response:
            if revoke:
                return {}
            data = json.loads(response.read(65537))
            if not isinstance(data, dict):
                raise ValueError('invalid token response')
            return data
    except HTTPError as error:
        with error:
            if error.code == 400 and json.loads(error.read(65537)).get('error') == 'invalid_grant':
                raise Revoked('grant revoked') from None
        raise ValueError('token exchange failed') from None


def authorize(cfg):
    state, verifier = secrets.token_urlsafe(32), secrets.token_urlsafe(48)
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip('=')
    result = {}

    class Callback(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            url = urlsplit(self.path)
            params = parse_qs(url.query)
            if (self.headers.get('Host') != host or url.path != '/callback'
                    or params.get('state') != [state] or len(result) > 0):
                self.send_error(400, 'Invalid callback')
                return
            codes = params.get('code', [])
            result['code'] = codes[0] if len(codes) == 1 and 'error' not in params else None
            self.send_response(200)
            self.send_header('Content-Type', 'text/plain')
            self.send_header('Cache-Control', 'no-store')
            self.end_headers()
            self.wfile.write(b'Return to Omega. You can close this tab.')

    with HTTPServer(('127.0.0.1', 0), Callback) as server:
        host = f'127.0.0.1:{server.server_port}'
        redirect = f'http://{host}/callback'
        common = dict(client_id=cfg['client_id'], redirect_uri=redirect)
        if cfg.get('send_resource'):
            common['resource'] = cfg['resource']
        query = dict(common, scope=cfg['scope'], state=state, response_type='code',
                     code_challenge=challenge, code_challenge_method='S256')
        if not webbrowser.open(cfg['authorization_endpoint'] + '?' + urlencode(query)):
            raise ValueError('browser unavailable')
        until = time.monotonic() + 180
        server.timeout = 1
        Callback.timeout = 3
        while not result and time.monotonic() < until:
            server.handle_request()
    if not result.get('code'):
        raise ValueError('login declined or expired')
    return post(cfg['token_endpoint'], dict(common, grant_type='authorization_code',
                                            code=result['code'], code_verifier=verifier))


def write(path, data):
    fd, name = tempfile.mkstemp(dir=path.parent)
    try:
        with os.fdopen(fd, 'w') as stream:
            json.dump(data, stream)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(name, path)
    finally:
        Path(name).unlink(missing_ok=True)


def read(path):
    if path.is_symlink() or not path.is_file() or path.stat().st_mode & 0o077:
        raise ValueError('invalid private state')
    return json.loads(path.read_text())


def execute(action, home, cfg):
    validate(cfg)
    home.mkdir(mode=0o700, parents=True, exist_ok=True)
    if home.is_symlink() or home.stat().st_uid != os.getuid() or home.stat().st_mode & 0o077:
        raise ValueError('private directory required')
    directory = os.open(home, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(directory, fcntl.LOCK_EX)
        return locked(action, home, cfg)
    finally:
        os.close(directory)


def locked(action, home, cfg):
    session, access = home / 'session.json', home / 'access.json'
    previous = read(session) if session.exists() else {}
    if previous and previous.get('issuer') != cfg:
        raise ValueError('issuer or resource changed')
    refresh = previous.get('refresh_token')

    def clear():
        access.unlink(missing_ok=True)
        session.unlink(missing_ok=True)

    if action == 'logout':
        try:
            if cfg.get('revocation_endpoint') and (refresh or access.exists()):
                post(cfg['revocation_endpoint'], dict(client_id=cfg['client_id'],
                     token=refresh or read(access)['access_token']), revoke=True)
        finally:
            clear()
        return {'status': 'signed_out'}
    now = int(time.time())
    if action in ('status', 'watch'):
        if not previous or not access.exists():
            if action == 'watch':
                raise ValueError('login required')
            return {'status': 'signed_out'}
        token = read(access)
        if token['resource'] != cfg['resource']:
            raise ValueError('wrong resource')
        remaining = token['expires_at'] - now
        if action == 'status' or remaining > 60:
            return {'status': 'active' if remaining > 5 else 'expired', 'expires_in': max(0, remaining)}
    if action == 'login':
        data = authorize(cfg)
        refresh = None
    else:
        if not refresh:
            raise ValueError('login required')
        fields = dict(client_id=cfg['client_id'], refresh_token=refresh, grant_type='refresh_token')
        if cfg.get('send_resource'):
            fields['resource'] = cfg['resource']
        try:
            data = post(cfg['token_endpoint'], fields)
        except Revoked:
            clear()
            raise
    key, expires = data['access_token'], int(data['expires_in'])
    refresh = data.get('refresh_token', refresh)
    if (data['token_type'].lower() != 'bearer' or expires <= 5 or not isinstance(key, str)
            or not key or not key.isascii() or not key.isprintable() or ' ' in key
            or (refresh is not None and not isinstance(refresh, str))):
        raise ValueError('invalid bearer response')
    write(session, dict(issuer=cfg, refresh_token=refresh))
    write(access, dict(resource=cfg['resource'], access_token=key, expires_at=now + expires))
    return {'status': 'active', 'expires_in': expires}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['login', 'status', 'refresh', 'watch', 'logout'])
    parser.add_argument('--config', required=True, type=Path, help='Operator-owned issuer JSON')
    parser.add_argument('--state', required=True, type=Path, help='Dedicated private directory')
    opts = parser.parse_args()
    try:
        cfg = json.loads(opts.config.read_text())
        while True:
            report = execute(opts.action, opts.state.absolute(), cfg)
            if opts.action != 'watch':
                print(json.dumps(report))
                return 0
            time.sleep(max(2, min(60, report['expires_in'] - 60, report['expires_in'] // 2)))
    except (OSError, ValueError, TypeError, KeyError, AttributeError, OverflowError):
        parser.exit(1, 'OAuth operation failed. Check issuer, callback, login and private state.\n')


if __name__ == '__main__':
    raise SystemExit(main())
