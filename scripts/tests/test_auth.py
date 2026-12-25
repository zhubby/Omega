import base64
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit
from urllib.request import urlopen
from threading import Thread

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import omega_auth as auth


class OAuthTest(unittest.TestCase):
    def setUp(self):
        private = tempfile.TemporaryDirectory()
        self.addCleanup(private.cleanup)
        self.home = Path(private.name)
        self.config = dict(authorization_endpoint='https://id.example/login',
                           token_endpoint='https://id.example/token',
                           client_id='omega-test', scope='openid offline_access',
                           resource='https://service.example/mcp', send_resource=True)
        self.token = dict(access_token='a', expires_in=900, token_type='Bearer', refresh_token='r')

    def test_pkce_loopback_state_and_rotation(self):
        captured = {}

        def browser(url):
            args = parse_qs(urlsplit(url).query)
            captured.update(args)
            def send():
                for state in ['incorrect', args['state'][0]]:
                    try:
                        with urlopen(args['redirect_uri'][0] + '?code=example&state=' + state, timeout=5):
                            pass
                    except OSError:
                        continue
            Thread(target=send, daemon=True).start()
            return True

        with patch.object(auth.webbrowser, 'open', browser), patch.object(auth, 'post', return_value=self.token) as send:
            auth.execute('login', self.home, self.config)
            fields = send.call_args.args[1]
            verifier = fields['code_verifier'].encode()
            challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier).digest()).decode().rstrip('=')
            self.assertEqual(captured['code_challenge'], [challenge])
            self.assertEqual(fields['resource'], self.config['resource'])
            self.assertEqual(fields['redirect_uri'], captured['redirect_uri'][0])
            self.assertEqual(auth.execute('status', self.home, self.config)['status'], 'active')
            for f in ['access.json', 'session.json']:
                self.assertEqual((self.home / f).stat().st_mode & 0o777, 0o600)
            self.assertNotIn('refresh_token', json.loads((self.home / 'access.json').read_text()))
            send.return_value = self.token | dict(refresh_token='rotated', access_token='b')
            auth.execute('refresh', self.home, self.config)
            self.assertEqual(send.call_args.args[1]['refresh_token'], 'r')
            self.assertEqual(json.loads((self.home / 'access.json').read_text())['access_token'], 'b')
            send.reset_mock()
            with self.assertRaises(ValueError):
                auth.execute('refresh', self.home, self.config | {'resource':'https://other.example/mcp'})
            send.assert_not_called()
            auth.execute('logout', self.home, self.config)
            self.assertFalse((self.home / 'access.json').exists())
            self.assertFalse((self.home / 'session.json').exists())

    def test_expiry_invalid_grant_and_revocation(self):
        cfg = self.config | {'revocation_endpoint': 'https://id.example/revoke'}
        with patch.object(auth, 'authorize', return_value=self.token):
            auth.execute('login', self.home, cfg)
            with patch('time.time', return_value=4102444800):
                self.assertEqual(auth.execute('status', self.home, cfg)['status'], 'expired')
            with patch.object(auth, 'post', side_effect=auth.Revoked):
                with self.assertRaises(auth.Revoked):
                    auth.execute('refresh', self.home, cfg)
            self.assertFalse((self.home / 'access.json').exists())
            auth.execute('login', self.home, cfg)
            with patch.object(auth, 'post') as revoke:
                auth.execute('logout', self.home, cfg)
                self.assertEqual(revoke.call_args.args[1]['token'], 'r')
            self.assertFalse((self.home / 'access.json').exists())

    def test_invalid_config_and_public_files(self):
        for change in [{'token_endpoint': 'http://id.example/token'},
                       {'token_endpoint': 'https://unrelated.example/token'},
                       {'resource': 'https://user:secret@service.example'},
                       {'authorization_endpoint':'https://example.com/?leak=true'},
                       {'send_resource':'true'}]:
            with self.assertRaises(ValueError):
                auth.execute('status', self.home, self.config | change)
        os.chmod(self.home, 0o755)
        with self.assertRaises(ValueError):
            auth.execute('status', self.home, self.config)
