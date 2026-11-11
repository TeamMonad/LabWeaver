"""Mint real short-lived test user tokens in dev/test, never synthesize principals."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import ssl
import tempfile
import urllib.parse
import urllib.request

@contextmanager
def verification_environment():
    stage = os.environ['LABWEAVER_STAGE']
    if stage not in ('dev', 'test'):
        raise ValueError('verification password client is unavailable in production')
    auth = json.loads(Path(os.environ['LABWEAVER_VERIFICATION_AUTH_FILE']).read_text())
    issuer = 'https://keycloak.labweaver.2018wzh.top/realms/lw-' + stage
    if auth['issuer'] != issuer:
        raise ValueError('verification realm mismatch')
    ca = auth.get('caFile', '/etc/ssl/certs/ca-certificates.crt')
    context = ssl.create_default_context(cafile=ca)
    def fetch(url, body=None):
        if not url.startswith(issuer + '/'):
            raise ValueError('verification token endpoint escaped its realm')
        request = urllib.request.Request(url, data=None if body is None else urllib.parse.urlencode(body).encode(), headers={'Content-Type': 'application/x-www-form-urlencoded'})
        with urllib.request.urlopen(request, context=context, timeout=30) as response:
            return json.load(response)
    discovery = fetch(issuer + '/.well-known/openid-configuration')
    if discovery['issuer'] != issuer:
        raise ValueError('OIDC discovery issuer mismatch')
    client = auth['passwordClient']
    with tempfile.TemporaryDirectory(prefix='lw-oidc-') as directory:
        env = {'LABWEAVER_TEST_OIDC_ISSUER': issuer, 'LABWEAVER_TEST_CA_FILE': ca, 'LABWEAVER_TEST_ALLOWED_CLIENT_IDS': client['clientId'], 'LABWEAVER_TEST_SERVICE_CLIENT_IDS': ','.join(auth['serviceClientIds'])}
        for key, user in [('USER_A', auth['users'][0]), ('USER_B', auth['users'][1]), ('ADMIN', auth['admin'])]:
            value = fetch(discovery['token_endpoint'], {'grant_type': 'password', 'client_id': client['clientId'], 'client_secret': client['clientSecret'], 'username': user['username'], 'password': user['password']})
            token = value['access_token']
            path = Path(directory) / (key.lower() + '.token')
            fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            with os.fdopen(fd, 'w') as stream:
                stream.write(token)
            env['LABWEAVER_TEST_' + key + '_TOKEN_FILE'] = str(path)
        yield env
