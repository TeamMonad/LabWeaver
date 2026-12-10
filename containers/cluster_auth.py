"""Mint real short-lived test user tokens in dev/test, never synthesize principals."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import ssl
import tempfile
import urllib.parse
import urllib.request

def accept_current_policies(supervisor, context, tokens):
    """Gateway consent is checked against the real stage Supervisor, so verification users
    accept whatever terms/privacy versions an administrator has published there."""
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), urllib.request.HTTPSHandler(context=context))
    def call(token, path, body=None):
        request = urllib.request.Request(supervisor + path, data=None if body is None else json.dumps(body).encode(), method='GET' if body is None else 'POST',
                                         headers={'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
        with opener.open(request, timeout=30) as response:
            return json.load(response)
    for token in tokens:
        consent = call(token, 'api/v1/policies/current')['consent']
        if not consent['accepted']:
            consent = call(token, 'api/v1/policies/accept', {'terms': consent['terms'], 'privacy': consent['privacy']})
            if not consent['accepted']:
                raise ValueError('verification user could not accept the published policies')

@contextmanager
def verification_environment():
    stage = os.environ['LABWEAVER_STAGE']
    if stage not in ('dev', 'test'):
        raise ValueError('verification password client is unavailable in production')
    auth = json.loads(Path(os.environ['LABWEAVER_VERIFICATION_AUTH_FILE']).read_text())
    # xtask passes the stage issuer from the deployment-site file; the realm name is fixed.
    issuer = os.environ['LABWEAVER_OIDC_ISSUER']
    origin, _, realm = issuer.rpartition('/realms/')
    if not issuer.startswith('https://') or realm != 'lw-' + stage:
        raise ValueError('verification issuer is not the stage realm')
    if auth['issuer'] != issuer:
        raise ValueError('verification realm mismatch')
    ca = os.environ.get('LABWEAVER_TEST_CA_FILE', auth.get('caFile', '/etc/ssl/certs/ca-certificates.crt'))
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
        def token_file(key, value):
            path = Path(directory) / (key.lower() + '.token')
            fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            with os.fdopen(fd, 'w') as stream:
                stream.write(value)
            return str(path)
        env = {'LABWEAVER_TEST_OIDC_ISSUER': issuer, 'LABWEAVER_TEST_CA_FILE': ca, 'LABWEAVER_TEST_ALLOWED_CLIENT_IDS': client['clientId'], 'LABWEAVER_TEST_SERVICE_CLIENT_IDS': ','.join(auth['serviceClientIds']),
               # Real browser login (gateway OIDC navigation) and Supervisor's Resource caller id.
               'LABWEAVER_TEST_USER_A_USERNAME': auth['users'][0]['username'], 'LABWEAVER_TEST_RESOURCE_CLIENT_ID': 'labweaver-resource'}
        env['LABWEAVER_TEST_USER_A_PASSWORD_FILE'] = token_file('USER_A_PASSWORD', auth['users'][0]['password'])
        # Mailpit API (dev/test SMTP sink) and campus-mock IdP users, written by stage bootstrap.
        if auth.get('mailpit'):
            env.update({'LABWEAVER_TEST_MAILPIT_API_BASE': auth['mailpit']['apiBase'], 'LABWEAVER_TEST_MAILPIT_USERNAME': auth['mailpit']['username']})
            env['LABWEAVER_TEST_MAILPIT_PASSWORD_FILE'] = token_file('MAILPIT_PASSWORD', auth['mailpit']['password'])
        if auth.get('campus'):
            env['LABWEAVER_TEST_CAMPUS_IDP_ALIAS'] = auth['campus']['identityProvider']
            env['LABWEAVER_TEST_CAMPUS_USERS_FILE'] = token_file('CAMPUS_USERS', json.dumps(auth['campus']['users']))
        user_tokens = []
        for key, user in [('USER_A', auth['users'][0]), ('USER_B', auth['users'][1]), ('ADMIN', auth['admin'])]:
            value = fetch(discovery['token_endpoint'], {'grant_type': 'password', 'client_id': client['clientId'], 'client_secret': client['clientSecret'], 'username': user['username'], 'password': user['password']})
            env['LABWEAVER_TEST_' + key + '_TOKEN_FILE'] = token_file(key, value['access_token'])
            user_tokens.append(value['access_token'])
        for index, consumer in enumerate(auth['consumers']):
            key = 'CONSUMER_' + ('A' if index == 0 else 'B')
            value = fetch(discovery['token_endpoint'], {'grant_type': 'client_credentials', 'client_id': consumer['clientId'], 'client_secret': consumer['clientSecret'], 'audience': 'labweaver-api'})
            env['LABWEAVER_TEST_' + key + '_TOKEN_FILE'] = token_file(key, value['access_token'])
        if os.environ.get('LABWEAVER_TEST_RESOURCE_CONFIG'):
            for key, client_id, secret_file, audience in [
                ('SUPERVISOR_SERVICE', 'labweaver-resource', '/etc/labweaver/service-client-secret', 'labweaver-supervisor'),
                ('SANDBOX_SERVICE', 'labweaver-sandbox', '/etc/labweaver/sandbox-client-secret', 'labweaver-resource'),
            ]:
                value = fetch(discovery['token_endpoint'], {'grant_type': 'client_credentials', 'client_id': client_id, 'client_secret': Path(secret_file).read_text().strip(), 'audience': audience})
                env['LABWEAVER_TEST_' + key + '_TOKEN_FILE'] = token_file(key, value['access_token'])
            supervisor = 'https://supervisor-service.lw-' + stage + '.svc:8443/'
            accept_current_policies(supervisor, context, user_tokens)
            env.update({
                'LABWEAVER_TEST_SUPERVISOR_BASE': supervisor,
                'LABWEAVER_TEST_DIRECTORY_CLIENT_ID': 'labweaver-supervisor-directory',
                'LABWEAVER_TEST_DIRECTORY_SECRET_FILE': '/etc/labweaver/directory-client-secret',
                'LABWEAVER_TEST_KEYCLOAK_ADMIN_BASE': origin + '/admin/realms/' + realm + '/',
                'LABWEAVER_TEST_KEYCLOAK_ADMIN_CLIENT_ID': 'labweaver-supervisor-admin',
                'LABWEAVER_TEST_KEYCLOAK_ADMIN_SECRET_FILE': '/etc/labweaver/keycloak-admin-client-secret',
            })
        # Native container spec fixture for the workspace journeys (M10): a valid
        # Resource profile naming the builtin pi image, which Resource resolves to
        # its catalog id at create time.
        spec = {
            'profile': {
                'name': 'pi-agent', 'imageId': '00000000-0000-0000-0000-000000000000',
                'imageName': 'pi', 'cpu': '2', 'memory': '4Gi', 'diskGiB': 20,
                'sudo': False, 'dockerMode': 'none', 'gpu': None, 'nodeGroup': None,
                'egressPolicy': 'workspace-agent', 'maxTimeoutSeconds': 86400,
            },
            'env': {}, 'ports': [], 'volumes': [], 'maxExpiresAt': None,
        }
        env['LABWEAVER_TEST_WORKSPACE_CONTAINER_SPEC_FILE'] = token_file('WORKSPACE_CONTAINER_SPEC', json.dumps(spec))
        env['LABWEAVER_TEST_CLUSTER_ID'] = auth['defaultClusterId']
        env['LABWEAVER_TEST_BASE_URL'] = os.environ['LABWEAVER_BASE_URL']
        yield env
