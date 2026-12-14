"""Per-stage Keycloak policy, SMTP, Mailpit and campus identity broker (delivery plan M8 item 1).

cluster-bootstrap.py's stage action calls these with its own `http`/`apply`/`kubectl`/`cert`
helpers; cluster_service_configs.py reads the same SMTP settings for Supervisor. Mail on
dev/test always goes to the stage Mailpit (never to a real school relay); prod uses the
`smtp_*` deployment inputs when they are all present, otherwise no SMTP is configured.
"""
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DAY = 86400
PASSWORD_POLICY = 'length(10) and notUsername'
# Supervisor syncs LOGIN for last_login_at and copies the rest into platform.audit_events.
EVENT_TYPES = ['LOGIN', 'LOGIN_ERROR', 'LOGOUT', 'UPDATE_PASSWORD', 'UPDATE_CREDENTIAL', 'RESET_PASSWORD', 'SEND_RESET_PASSWORD', 'EXECUTE_ACTIONS', 'IDENTITY_PROVIDER_FIRST_LOGIN', 'IDENTITY_PROVIDER_LOGIN']
EVENTS_EXPIRATION = 365 * DAY
PAT_CLIENT = 'labweaver-pat'
# Gateway-served authorization-code + PKCE callback of personal access token creation.
PAT_CALLBACK_PATH = '/auth/tokens/callback'
PAT_MAX_SECONDS = 90 * DAY
# User attributes imported from the campus IdP; also emitted as claims to portal clients.
CAMPUS_ATTRIBUTES = ('department', 'staffType')
CAMPUS_ALIAS = 'campus'
CAMPUS_CLIENT = 'campus-broker'
MAILPIT_SMTP_PORT = 1025
MAILPIT_API_PORT = 8025
SMTP_KEYS = ('smtp_host', 'smtp_port', 'smtp_from', 'smtp_username', 'smtp_password_file')
CAMPUS_KEYS = ('campus_idp_issuer', 'campus_idp_client_id', 'campus_idp_client_secret_file', 'campus_idp_username_claim', 'campus_idp_department_claim', 'campus_idp_staff_type_claim')


def _protected_text(path):
    path = Path(path)
    if not path.is_absolute() or path.is_symlink() or not path.is_file() or path.stat().st_mode & 0o077:
        raise ValueError('protected deployment input must be an absolute regular 0600 file: ' + str(path))
    if path.resolve().is_relative_to(ROOT):
        raise ValueError('protected deployment input must be outside the repository')
    return path.read_text().strip()


def _complete(config, keys, what):
    present = [key for key in keys if config.get(key) not in (None, '')]
    if present and len(present) != len(keys):
        raise ValueError(what + ' deployment inputs are incomplete; missing ' + ', '.join(key for key in keys if key not in present))
    return bool(present)


def mailpit_credentials():
    import secrets
    return {'smtpUsername': 'labweaver', 'smtpPassword': secrets.token_hex(24), 'apiUsername': 'acceptance', 'apiPassword': secrets.token_hex(24)}


def mailpit_api_base(stage):
    return 'https://mailpit.lw-' + stage + '.svc:' + str(MAILPIT_API_PORT) + '/'


def smtp_settings(config, site, stage, private):
    """The stage's SMTP relay as {host, port, from, username, password, tls}, or None."""
    if stage != 'prod':
        credentials = json.loads(_protected_text(Path(private) / ('mailpit-' + stage + '.json')))
        return {'host': 'mailpit.lw-' + stage + '.svc', 'port': MAILPIT_SMTP_PORT, 'from': 'noreply@' + site.portal(stage), 'username': credentials['smtpUsername'], 'password': credentials['smtpPassword'], 'tls': 'starttls'}
    if not _complete(config, SMTP_KEYS, 'SMTP'):
        return None
    port = config['smtp_port']
    if not isinstance(port, int) or not 0 < port < 65536:
        raise ValueError('smtp_port must be an integer port')
    if '@' not in str(config['smtp_from']):
        raise ValueError('smtp_from must be an email address')
    # Credentials never cross the network in plaintext: 465 is implicit TLS, every other port STARTTLS.
    return {'host': str(config['smtp_host']), 'port': port, 'from': str(config['smtp_from']), 'username': str(config['smtp_username']), 'password': _protected_text(config['smtp_password_file']), 'tls': 'implicit' if port == 465 else 'starttls'}


def supervisor_smtp(settings, password_ref):
    return {'host': settings['host'], 'port': settings['port'], 'from': settings['from'], 'username': settings['username'], 'passwordSecretRef': password_ref, 'tls': settings['tls']}


def realm_smtp_server(settings, stage):
    if settings is None:
        return {}
    server = {'host': settings['host'], 'port': str(settings['port']), 'from': settings['from'], 'fromDisplayName': 'LabWeaver', 'auth': 'true', 'user': settings['username'], 'password': settings['password']}
    # Shared Keycloak's JVM trust store has public CAs only, not a stage CA; the dev/test
    # Mailpit hop stays inside the cluster (NetworkPolicy: lw-identity -> mailpit:1025).
    tls = 'none' if stage != 'prod' else settings['tls']
    server.update({'starttls': str(tls == 'starttls').lower(), 'ssl': str(tls == 'implicit').lower()})
    return server


def campus_upstream(config):
    """Production campus IdP from deployment inputs, or None when they are absent."""
    if not _complete(config, CAMPUS_KEYS, 'campus IdP'):
        return None
    issuer = str(config['campus_idp_issuer']).rstrip('/')
    if not issuer.startswith('https://'):
        raise ValueError('campus_idp_issuer must be an https URL')
    return {'issuer': issuer, 'clientId': str(config['campus_idp_client_id']), 'clientSecret': _protected_text(config['campus_idp_client_secret_file']), 'displayName': str(config.get('campus_idp_display_name') or '统一身份认证'),
            'claims': {'username': str(config['campus_idp_username_claim']), 'department': str(config['campus_idp_department_claim']), 'staffType': str(config['campus_idp_staff_type_claim'])}}


def identity_drift(recorded, current):
    """Recorded identities may gain entries (a new client) but never change or lose one."""
    if isinstance(recorded, dict):
        return not isinstance(current, dict) or any(key not in current or identity_drift(value, current[key]) for key, value in recorded.items())
    return recorded != current


def attribute_claim(attribute, claim=None):
    return {'name': 'claim-' + (claim or attribute), 'protocol': 'openid-connect', 'protocolMapper': 'oidc-usermodel-attribute-mapper',
            'config': {'user.attribute': attribute, 'claim.name': claim or attribute, 'jsonType.label': 'String', 'multivalued': 'false', 'id.token.claim': 'true', 'access.token.claim': 'true', 'userinfo.token.claim': 'true'}}


def realm_policy(realm, smtp_server):
    """Partial realm representation for PUT /admin/realms/{realm}; Keycloak keeps omitted fields."""
    attributes = dict(realm.get('attributes') or {})
    attributes['adminEventsExpiration'] = str(EVENTS_EXPIRATION)
    return {'passwordPolicy': PASSWORD_POLICY,
            'bruteForceProtected': True, 'permanentLockout': False, 'failureFactor': 10, 'maxFailureWaitSeconds': 900,
            'offlineSessionMaxLifespanEnabled': True, 'offlineSessionMaxLifespan': PAT_MAX_SECONDS, 'offlineSessionIdleTimeout': PAT_MAX_SECONDS,
            'resetPasswordAllowed': bool(smtp_server), 'smtpServer': smtp_server, 'attributes': attributes}


def configure_realm(http, admin_url, token, smtp_server):
    realm = http(admin_url, token=token)
    http(admin_url, 'PUT', realm_policy(realm, smtp_server), token=token)
    events = http(admin_url + '/events/config', token=token)
    listeners = sorted(set(events.get('eventsListeners') or []) | {'jboss-logging'})
    http(admin_url + '/events/config', 'PUT', {'eventsEnabled': True, 'eventsExpiration': EVENTS_EXPIRATION, 'eventsListeners': listeners, 'enabledEventTypes': EVENT_TYPES, 'adminEventsEnabled': True, 'adminEventsDetailsEnabled': False}, token=token)
    realm = http(admin_url, token=token)
    events = http(admin_url + '/events/config', token=token)
    if realm.get('passwordPolicy') != PASSWORD_POLICY or not realm.get('bruteForceProtected') or realm.get('failureFactor') != 10 or realm.get('maxFailureWaitSeconds') != 900 \
            or not realm.get('offlineSessionMaxLifespanEnabled') or realm.get('offlineSessionMaxLifespan') != PAT_MAX_SECONDS or realm.get('resetPasswordAllowed') != bool(smtp_server) \
            or not events.get('eventsEnabled') or not events.get('adminEventsEnabled') or events.get('eventsExpiration') != EVENTS_EXPIRATION or not set(EVENT_TYPES) <= set(events.get('enabledEventTypes') or []):
        raise ValueError('Keycloak did not retain the realm security/event policy')
    return {'passwordPolicy': realm['passwordPolicy'], 'bruteForce': {'failureFactor': realm['failureFactor'], 'maxFailureWaitSeconds': realm['maxFailureWaitSeconds']}, 'offlineSessionMaxLifespan': realm['offlineSessionMaxLifespan'],
            'events': {'expiration': events['eventsExpiration'], 'types': sorted(events['enabledEventTypes']), 'admin': events['adminEventsEnabled']}, 'smtp': bool(smtp_server)}


def ensure_role(http, admin_url, name, token):
    if not any(role['name'] == name for role in http(admin_url + '/roles', token=token)):
        http(admin_url + '/roles', 'POST', {'name': name}, token=token)
    return http(admin_url + '/roles/' + name, token=token)


def ensure_profile_attributes(http, admin_url, token, names, optional=()):
    """Declare admin-managed user-profile attributes (Keycloak drops undeclared ones) and
    drop the `required` rule of the `optional` built-ins, so VERIFY_PROFILE never stops
    a first login for an attribute the platform does not require."""
    profile = http(admin_url + '/users/profile', token=token)
    declared = {attribute['name'] for attribute in profile['attributes']}
    missing = [name for name in names if name not in declared]
    relaxed = [attribute for attribute in profile['attributes'] if attribute['name'] in optional and 'required' in attribute]
    for attribute in relaxed:
        del attribute['required']
    if missing or relaxed:
        profile['attributes'] += [{'name': name, 'displayName': name, 'multivalued': False, 'permissions': {'view': ['admin'], 'edit': ['admin']}, 'validations': {'length': {'max': 255}}} for name in missing]
        http(admin_url + '/users/profile', 'PUT', profile, token=token)
        current = http(admin_url + '/users/profile', token=token)['attributes']
        if not set(names) <= {a['name'] for a in current} or any(a['name'] in optional and 'required' in a for a in current):
            raise ValueError('Keycloak did not retain the user profile attributes')


def ensure_named(http, collection, token, desired, kind):
    """Create or correct named mappers (client protocol mappers or IdP mappers) in place."""
    existing = {item['name']: item for item in http(collection, token=token)}
    for item in desired:
        found = existing.get(item['name'])
        if found is None:
            http(collection, 'POST', item, token=token)
        elif found.get(kind) != item[kind] or any(found.get('config', {}).get(key) != value for key, value in item['config'].items()):
            http(collection + '/' + found['id'], 'PUT', {**item, 'id': found['id']}, token=token)


def bind_default_scopes(http, admin_url, client_id, names, available, token, *, exact=False):
    endpoint = admin_url + '/clients/' + client_id + '/default-client-scopes'
    before = {scope['name'] for scope in http(endpoint, token=token)}
    if exact:
        for name in before.difference(names):
            http(endpoint + '/' + available[name], 'DELETE', token=token)
    for name in names:
        if name not in before:
            http(endpoint + '/' + available[name], 'PUT', token=token)
    after = sorted(scope['name'] for scope in http(endpoint, token=token))
    if not set(names).issubset(after) or (exact and sorted(names) != after):
        raise ValueError('Keycloak did not retain required standard client scope bindings')
    return {'before': sorted(before), 'after': after}


def bind_optional_scopes(http, admin_url, client_id, names, available, token):
    """Make the client's optional scopes exactly `names`."""
    endpoint = admin_url + '/clients/' + client_id + '/optional-client-scopes'
    before = {scope['name']: scope['id'] for scope in http(endpoint, token=token)}
    for name, scope_id in before.items():
        if name not in names:
            http(endpoint + '/' + scope_id, 'DELETE', token=token)
    for name in names:
        if name not in before:
            http(endpoint + '/' + available[name], 'PUT', token=token)
    after = sorted(scope['name'] for scope in http(endpoint, token=token))
    if after != sorted(names):
        raise ValueError('Keycloak optional client scopes differ from the plan')
    return {'before': sorted(before), 'after': after}


def verify_resource_grants(http, admin_url, token, client_id, user_id, resource_id):
    """Existing service accounts must not retain another service's grants."""
    base = admin_url + '/clients/' + client_id
    validate_resource_grants(resource_id, http(base + '/scope-mappings', token=token),
                             http(admin_url + '/users/' + user_id + '/role-mappings', token=token),
                             http(base + '/protocol-mappers/models', token=token))


def validate_resource_grants(resource_id, scopes, roles, mappers):
    for mappings in (scopes, roles):
        grants = {(client['id'], role['name']) for client in mappings.get('clientMappings', {}).values()
                  for role in client.get('mappings', [])}
        if grants != {(resource_id, 'invoke')} or scopes.get('realmMappings'):
            raise ValueError('restricted clients must be scoped exclusively to Resource invoke')
    audiences = [m['config'].get('included.custom.audience') for m in mappers if m['protocolMapper'] == 'oidc-audience-mapper']
    if audiences != ['labweaver-resource']:
        raise ValueError('unexpected restricted service client audience')


def mock_users():
    import secrets
    users = [('campus-student', '20260001', 'student', 'Student'), ('campus-staff', '10260001', 'faculty', 'Staff')]
    return {'users': [{'username': username, 'password': secrets.token_urlsafe(24), 'email': username + '@campus-mock.invalid', 'firstName': 'Campus', 'lastName': last,
                       'attributes': {'studentNumber': number, 'department': 'computer-science', 'staffType': staff}} for username, number, staff, last in users]}


def campus_mock(http, identity, token, stage, users):
    """dev/test upstream OIDC IdP realm lw-<stage>-campus-mock; returns the broker upstream."""
    realm = 'lw-' + stage + '-campus-mock'
    realms = identity + '/admin/realms'
    if not any(item['realm'] == realm for item in http(realms, token=token)):
        http(realms, 'POST', {'realm': realm, 'enabled': True, 'sslRequired': 'all', 'registrationAllowed': False, 'attributes': {'labweaver-managed-by': 'v3-campus-mock'}}, token=token)
    admin_url = realms + '/' + realm
    if http(admin_url, token=token).get('attributes', {}).get('labweaver-managed-by') != 'v3-campus-mock':
        raise ValueError('refusing to adopt an unowned campus mock realm')
    ensure_profile_attributes(http, admin_url, token, ('studentNumber',) + CAMPUS_ATTRIBUTES)
    broker = identity + '/realms/lw-' + stage + '/broker/' + CAMPUS_ALIAS + '/endpoint'
    definition = {'clientId': CAMPUS_CLIENT, 'enabled': True, 'protocol': 'openid-connect', 'publicClient': False, 'standardFlowEnabled': True, 'implicitFlowEnabled': False, 'directAccessGrantsEnabled': False, 'serviceAccountsEnabled': False,
                  'fullScopeAllowed': False, 'redirectUris': [broker], 'webOrigins': [], 'defaultClientScopes': ['basic', 'profile', 'email'], 'optionalClientScopes': [],
                  'attributes': {'pkce.code.challenge.method': 'S256', 'post.logout.redirect.uris': broker + '/logout_response'},
                  'protocolMappers': [attribute_claim(name) for name in ('studentNumber',) + CAMPUS_ATTRIBUTES]}
    found = http(admin_url + '/clients?clientId=' + CAMPUS_CLIENT, token=token)
    if found:
        definition['id'] = found[0]['id']
        http(admin_url + '/clients/' + found[0]['id'], 'PUT', definition, token=token)
    else:
        http(admin_url + '/clients', 'POST', definition, token=token)
        found = http(admin_url + '/clients?clientId=' + CAMPUS_CLIENT, token=token)
    client = found[0]['id']
    ensure_named(http, admin_url + '/clients/' + client + '/protocol-mappers/models', token, definition['protocolMappers'], 'protocolMapper')
    available = {scope['name']: scope['id'] for scope in http(admin_url + '/client-scopes', token=token)}
    bind_default_scopes(http, admin_url, client, definition['defaultClientScopes'], available, token)
    for user in users:
        body = {'username': user['username'], 'enabled': True, 'email': user['email'], 'emailVerified': True, 'firstName': user['firstName'], 'lastName': user['lastName'], 'attributes': {key: [value] for key, value in user['attributes'].items()}}
        existing = http(admin_url + '/users?exact=true&username=' + user['username'], token=token)
        if existing:
            http(admin_url + '/users/' + existing[0]['id'], 'PUT', body, token=token)
        else:
            http(admin_url + '/users', 'POST', body, token=token)
            existing = http(admin_url + '/users?exact=true&username=' + user['username'], token=token)
        # Verification signs in with the recorded password, so re-runs restore it.
        http(admin_url + '/users/' + existing[0]['id'] + '/reset-password', 'PUT', {'type': 'password', 'value': user['password'], 'temporary': False}, token=token)
    secret = http(admin_url + '/clients/' + client + '/client-secret', token=token)['value']
    return {'issuer': identity + '/realms/' + realm, 'clientId': CAMPUS_CLIENT, 'clientSecret': secret, 'displayName': '统一身份认证（测试）',
            'claims': {'username': 'studentNumber', 'department': 'department', 'staffType': 'staffType'}}


def campus_identity_provider(http, admin_url, token, upstream):
    """OIDC IdP `campus` in the stage realm: username from the student/staff number claim, attributes imported once."""
    discovery = http(upstream['issuer'] + '/.well-known/openid-configuration')
    if discovery.get('issuer') != upstream['issuer']:
        raise ValueError('campus IdP discovery issuer mismatch')
    config = {'issuer': upstream['issuer'], 'authorizationUrl': discovery['authorization_endpoint'], 'tokenUrl': discovery['token_endpoint'], 'jwksUrl': discovery['jwks_uri'], 'useJwksUrl': 'true', 'validateSignature': 'true',
              'clientId': upstream['clientId'], 'clientSecret': upstream['clientSecret'], 'clientAuthMethod': 'client_secret_post', 'pkceEnabled': 'true', 'pkceMethod': 'S256', 'defaultScope': 'openid profile email', 'syncMode': 'IMPORT'}
    for key, field in (('userInfoUrl', 'userinfo_endpoint'), ('logoutUrl', 'end_session_endpoint')):
        if discovery.get(field):
            config[key] = discovery[field]
    definition = {'alias': CAMPUS_ALIAS, 'displayName': upstream['displayName'], 'providerId': 'oidc', 'enabled': True, 'hideOnLogin': False, 'trustEmail': False, 'storeToken': False, 'addReadTokenRoleOnCreate': False, 'linkOnly': False,
                  'firstBrokerLoginFlowAlias': 'first broker login', 'config': config}
    instances = admin_url + '/identity-provider/instances'
    existing = [item for item in http(instances, token=token) if item['alias'] == CAMPUS_ALIAS]
    if existing:
        http(instances + '/' + CAMPUS_ALIAS, 'PUT', {**definition, 'internalId': existing[0]['internalId']}, token=token)
    else:
        http(instances, 'POST', definition, token=token)
    claims = upstream['claims']
    mappers = [{'name': 'username', 'identityProviderAlias': CAMPUS_ALIAS, 'identityProviderMapper': 'oidc-username-idp-mapper', 'config': {'template': '${CLAIM.' + claims['username'] + '}', 'target': 'LOCAL', 'syncMode': 'IMPORT'}}]
    mappers += [{'name': attribute, 'identityProviderAlias': CAMPUS_ALIAS, 'identityProviderMapper': 'oidc-user-attribute-idp-mapper', 'config': {'claim': claims[attribute], 'user.attribute': attribute, 'syncMode': 'IMPORT'}} for attribute in CAMPUS_ATTRIBUTES]
    ensure_named(http, instances + '/' + CAMPUS_ALIAS + '/mappers', token, mappers, 'identityProviderMapper')
    current = http(instances + '/' + CAMPUS_ALIAS, token=token)
    if current['config'].get('issuer') != upstream['issuer'] or current['config'].get('syncMode') != 'IMPORT':
        raise ValueError('Keycloak did not retain the campus IdP registration')
    return {'alias': CAMPUS_ALIAS, 'issuer': upstream['issuer'], 'clientId': upstream['clientId'], 'claims': claims}


def deploy_mailpit(apply, kubectl, cert, image, stage, credentials):
    """dev/test SMTP sink in lw-<stage>: STARTTLS/HTTPS with the stage CA, SMTP AUTH and API basic auth."""
    ns = 'lw-' + stage
    labels = {'app': 'mailpit'}
    cert('mailpit', ns, ['mailpit', 'mailpit.' + ns + '.svc'])
    apply({'apiVersion': 'v1', 'kind': 'Secret', 'metadata': {'name': 'mailpit-auth', 'namespace': ns}, 'type': 'Opaque',
           'stringData': {'smtp-auth': credentials['smtpUsername'] + ':' + credentials['smtpPassword'], 'ui-auth': credentials['apiUsername'] + ':' + credentials['apiPassword']}})
    env = [{'name': 'MP_SMTP_AUTH', 'valueFrom': {'secretKeyRef': {'name': 'mailpit-auth', 'key': 'smtp-auth'}}},
           {'name': 'MP_UI_AUTH', 'valueFrom': {'secretKeyRef': {'name': 'mailpit-auth', 'key': 'ui-auth'}}},
           # Keycloak cannot verify the stage CA, so it authenticates without STARTTLS (see realm_smtp_server).
           {'name': 'MP_SMTP_AUTH_ALLOW_INSECURE', 'value': 'true'},
           {'name': 'MP_SMTP_TLS_CERT', 'value': '/run/tls/tls.crt'}, {'name': 'MP_SMTP_TLS_KEY', 'value': '/run/tls/tls.key'},
           {'name': 'MP_UI_TLS_CERT', 'value': '/run/tls/tls.crt'}, {'name': 'MP_UI_TLS_KEY', 'value': '/run/tls/tls.key'},
           {'name': 'MP_SMTP_BIND_ADDR', 'value': '0.0.0.0:' + str(MAILPIT_SMTP_PORT)}, {'name': 'MP_UI_BIND_ADDR', 'value': '0.0.0.0:' + str(MAILPIT_API_PORT)},
           {'name': 'MP_DATABASE', 'value': '/data/mailpit.db'}, {'name': 'MP_MAX_MESSAGES', 'value': '5000'}, {'name': 'MP_DISABLE_VERSION_CHECK', 'value': 'true'}]
    apply({'apiVersion': 'apps/v1', 'kind': 'Deployment', 'metadata': {'name': 'mailpit', 'namespace': ns, 'labels': labels}, 'spec': {
        'replicas': 1, 'strategy': {'type': 'Recreate'}, 'selector': {'matchLabels': labels},
        'template': {'metadata': {'labels': labels}, 'spec': {
            'automountServiceAccountToken': False, 'enableServiceLinks': False,
            'securityContext': {'runAsNonRoot': True, 'runAsUser': 1000, 'runAsGroup': 1000, 'fsGroup': 1000, 'seccompProfile': {'type': 'RuntimeDefault'}},
            'containers': [{'name': 'mailpit', 'image': image, 'env': env,
                            'ports': [{'name': 'smtp', 'containerPort': MAILPIT_SMTP_PORT}, {'name': 'https', 'containerPort': MAILPIT_API_PORT}],
                            'securityContext': {'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True, 'capabilities': {'drop': ['ALL']}},
                            'readinessProbe': {'tcpSocket': {'port': MAILPIT_API_PORT}, 'periodSeconds': 10},
                            'livenessProbe': {'tcpSocket': {'port': MAILPIT_SMTP_PORT}, 'periodSeconds': 20},
                            'resources': {'requests': {'cpu': '50m', 'memory': '64Mi'}, 'limits': {'cpu': '500m', 'memory': '256Mi'}},
                            'volumeMounts': [{'name': 'tls', 'mountPath': '/run/tls', 'readOnly': True}, {'name': 'data', 'mountPath': '/data'}, {'name': 'tmp', 'mountPath': '/tmp'}]}],
            'volumes': [{'name': 'tls', 'secret': {'secretName': 'mailpit-tls', 'defaultMode': 0o440}}, {'name': 'data', 'emptyDir': {'sizeLimit': '1Gi'}}, {'name': 'tmp', 'emptyDir': {}}]}}}})
    apply({'apiVersion': 'v1', 'kind': 'Service', 'metadata': {'name': 'mailpit', 'namespace': ns, 'labels': labels}, 'spec': {'selector': labels, 'ports': [
        {'name': 'smtp', 'port': MAILPIT_SMTP_PORT, 'targetPort': 'smtp', 'protocol': 'TCP'}, {'name': 'https', 'port': MAILPIT_API_PORT, 'targetPort': 'https', 'protocol': 'TCP'}]}})
    # Additive to the chart's stage-services policy: this stage (Supervisor, verification Jobs)
    # uses SMTP and the API; shared Keycloak in lw-identity only SMTP.
    apply({'apiVersion': 'networking.k8s.io/v1', 'kind': 'NetworkPolicy', 'metadata': {'name': 'mailpit', 'namespace': ns}, 'spec': {
        'podSelector': {'matchLabels': labels}, 'policyTypes': ['Ingress'],
        'ingress': [{'from': [{'podSelector': {}}], 'ports': [{'port': MAILPIT_SMTP_PORT, 'protocol': 'TCP'}, {'port': MAILPIT_API_PORT, 'protocol': 'TCP'}]},
                    {'from': [{'namespaceSelector': {'matchLabels': {'kubernetes.io/metadata.name': 'lw-identity'}}}], 'ports': [{'port': MAILPIT_SMTP_PORT, 'protocol': 'TCP'}]}]}})
    kubectl('-n', ns, 'rollout', 'status', 'deployment/mailpit', '--timeout=5m')
