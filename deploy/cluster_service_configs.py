"""Render protected V0 startup files from the deployed stage and immutable image receipt."""
import base64
import ipaddress
import json
from pathlib import Path
import re
import secrets
import time
import urllib.parse
import uuid

import yaml

from cluster_identity import PAT_CLIENT, smtp_settings, supervisor_smtp
from cluster_site import ARTIFACT_STORE, BACKUP_STORE, STAGES, UUID, Site


PROJECT_DEFAULTS = {'cpu': '4', 'memory': '8Gi', 'storageGiB': 50, 'gpu': 0, 'vmCount': 1,
                    'privilegedContainers': False}
PYTORCH = 'pytorch-cu126'


def pytorch_p40(config, stage, digest):
    """The operator must bind the actual device check to this immutable build and placement."""
    grants = config.get('pytorchP40') or {}
    grant = grants.get(stage) if isinstance(grants, dict) else None
    fields = {'imageDigest', 'nodeGroup', 'mode', 'check', 'resourceId', 'executionId'}
    if not digest or not isinstance(grant, dict) or grant.keys() != fields:
        return None
    for key in ('resourceId', 'executionId'):
        if not isinstance(grant[key], str) or not UUID.fullmatch(grant[key]) or not uuid.UUID(grant[key]).int:
            return None
    check = grant['check']
    if (grant['imageDigest'] != digest or grant['mode'] not in ('exclusive', 'time_slice')
            or not isinstance(grant['nodeGroup'], str)
            or not re.fullmatch('[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?', grant['nodeGroup'])
            or not isinstance(check, dict) or not isinstance(check.get('device'), str)
            or 'P40' not in check['device'].split() or check.get('capability') != [6, 1]
            or check.get('torch') != '2.14.1+cu126' or check.get('cuda') != '12.6'
            or check.get('sumOfSquares') != sum(i * i for i in range(1, 129))
            or check.get('matmul') != [128, 128]):
        return None
    return grant


def _builtin_images(images, registry, features, *, config=None, stage=None):
    names = ['ubuntu-24.04', 'ubuntu-24.04-docker', 'cuda-check']
    if features == 'full':
        names.extend(['ubuntu-24.04-desktop', 'pi', 'grader-reference', 'grader-templates',
                      'xv6-lab', 'grader-xv6'])
        if pytorch_p40(config or {}, stage, images.get(PYTORCH)):
            names.append(PYTORCH)
    for name in ['toolbox', 'task-io', 'buildkit', *names]:
        prefix = f'{registry}/labweaver/{name}@sha256:'
        if not re.fullmatch(re.escape(prefix) + '[0-9a-f]{64}', images.get(name, '')):
            raise ValueError(f'stage runtime image digest receipt required for {name}')
    return [{'name': name, 'kind': 'container', 'reference': images[name]} for name in names]


def _routing_sample(config, stage, grader):
    # Only an explicit grant for this stage can enable the probe. Never derive
    # authorization from the VM catalog, CLI uploads, or another stage.
    grants = config.get('routingSample')
    if grants is None:
        return None
    if not isinstance(grants, dict) or not grants.keys() <= set(STAGES):
        raise ValueError('routingSample must be keyed by stage')
    grant = grants.get(stage)
    if grant is None:
        return None
    fields = {'imageSha256', 'templateVersionId', 'graderDigest'}
    if not isinstance(grant, dict) or grant.keys() != fields or not all(isinstance(v, str) for v in grant.values()):
        raise ValueError('routingSample requires exactly imageSha256, templateVersionId and graderDigest')
    version = grant['templateVersionId']
    if not re.fullmatch('[0-9a-f]{64}', grant['imageSha256']) or not UUID.fullmatch(version) or not uuid.UUID(version).int:
        raise ValueError('invalid routingSample image hash or template version')
    if grant['graderDigest'] != grader:
        raise ValueError('routingSample grader does not match the current stage release')
    return grant


def render(root, stage, private, config, get, kubectl, save, credentials, features='sandbox'):
    ns = 'lw-' + stage
    site = Site(config)
    profile = site.stage_values(yaml.safe_load((root / 'deploy/profiles' / (stage + '.yaml')).read_text()), stage)
    # The images of the apply in progress: `cluster apply` and `cluster promote` write
    # release-values.json before this step; digests.json is only saved after a
    # successful apply, so a first promotion has none yet.
    images = json.loads((root / '.tmp/cluster' / stage / 'release-values.json').read_text())['images']
    lock = yaml.safe_load((root / 'deploy/versions.lock.yml').read_text())
    builtin_images = _builtin_images(images, site.registry, features, config=config, stage=stage)
    routing = _routing_sample(config, stage, images['grader-templates']) if features == 'full' else None
    account = json.loads((private / ('v3-' + stage + '.json')).read_text())
    clients = json.loads((private / ('v3-' + stage + '-clients.json')).read_text())
    identity_path = private / ('service-identity-' + stage + '.json')
    if identity_path.exists():
        identity = json.loads(identity_path.read_text())
    else:
        # UUIDv7 timestamp + version/variant + cryptographically random remaining bits.
        value = (int(time.time() * 1000) << 80) | (7 << 76) | (secrets.randbits(12) << 64) | (2 << 62) | secrets.randbits(62)
        identity = {'clusterId': str(uuid.UUID(int=value)), 'sessionKey': 'v1:' + secrets.token_urlsafe(32)}
        save(identity_path, identity)
    base = '/etc/labweaver/'
    issuer = site.issuer(stage)
    portal = site.portal_url(stage)
    service_url = lambda name: 'https://' + name + '.' + ns + '.svc:8443/'
    for field in ['credentialKey', 'resourceSecretKey', 'sandboxSecretKey']:
        if field not in identity:
            identity[field] = 'v1:' + secrets.token_urlsafe(32)
            save(identity_path, identity)
    for field in ['resourceIdempotencyKey', 'sandboxIdempotencyKey']:
        if field not in identity:
            identity[field] = secrets.token_urlsafe(32)
            save(identity_path, identity)
    # Builtin Sandbox profiles reference Resource builtin catalog images; seeded once, never overwritten.
    sandbox_limits = {
        'maxTimeoutSeconds': 3600,
        'idleDefaultSeconds': 1800,
        'idleMaxSeconds': 7200,
        'lifetimeDefaultSeconds': 14400,
        'lifetimeMaxSeconds': 86400,
        'maxActivePerSubject': 2,
    }
    builtin_profiles = [
        {
            'name': 'ubuntu-24.04', 'builtinImage': 'ubuntu-24.04', 'cpu': '1', 'memory': '2Gi', 'diskGiB': 5,
            'sudo': True, 'dockerMode': 'none', 'egressPolicy': 'public-web', **sandbox_limits,
        },
        {
            'name': 'ubuntu-24.04-docker', 'builtinImage': 'ubuntu-24.04-docker', 'cpu': '2', 'memory': '4Gi', 'diskGiB': 20,
            'sudo': True, 'dockerMode': 'rootless', 'egressPolicy': 'public-web', **sandbox_limits,
        },
    ]
    interactive = ['labweaver-web', 'labweaver-cli', 'labweaver-pi', PAT_CLIENT]
    if stage != 'prod':
        interactive.append('labweaver-verification')
    stage_ca = base64.b64decode(get('secret', 'stage-ca', ns)['data']['tls.crt']).decode()
    trust = Path('/etc/ssl/certs/ca-certificates.crt').read_text() + '\n' + stage_ca + '\n' + get('configmap', 'kube-root-ca.crt', ns)['data']['ca.crt']
    kubeadm = yaml.safe_load(get('configmap', 'kubeadm-config', 'kube-system')['data']['ClusterConfiguration'])
    cilium = get('configmap', 'cilium-config', 'kube-system')['data']
    nodes = json.loads(kubectl('get', 'nodes', '-o', 'json'))['items']
    node_cidrs = sorted({
        str(ipaddress.ip_network(a['address'] + ('/32' if ':' not in a['address'] else '/128')))
        for n in nodes for a in n['status']['addresses'] if a['type'] == 'InternalIP'
    })
    node_cidrs.extend(site.node_cidrs)
    network = {
        'pod_cidrs': list(dict.fromkeys([kubeadm['networking']['podSubnet'], *cilium['cluster-pool-ipv4-cidr'].split(',')])),
        'service_cidrs': kubeadm['networking']['serviceSubnet'].split(','),
        'node_cidrs': node_cidrs,
        'dns_namespace': 'kube-system',
        'dns_service': 'kube-dns',
    }
    # The single node-admin stage is whichever stage bootstrap bound lw-node-admin to.
    holders = [candidate for candidate in ['dev', 'test', 'prod'] if get('clusterrolebinding', 'lw-' + candidate + '-node-admin') is not None]
    if len(holders) > 1:
        raise ValueError('more than one stage holds lw-node-admin')
    node_admin_stage = holders[0] if holders else None
    kubeconfig = {
        'apiVersion': 'v1',
        'kind': 'Config',
        'current-context': 'stage',
        'clusters': [{'name': 'stage', 'cluster': {'server': 'https://kubernetes.default.svc:443', 'certificate-authority': '/run/kubernetes/ca.crt'}}],
        'contexts': [{'name': 'stage', 'context': {'cluster': 'stage', 'user': 'worker', 'namespace': ns}}],
        'users': [{'name': 'worker', 'user': {'tokenFile': '/run/kubernetes/token'}}],
    }
    sources = {}
    services = [
        ('resource-service', 'resource'),
        ('resource-worker', 'resource'),
        ('sandbox-service', 'sandbox'),
        ('supervisor-service', 'platform'),
        ('access-gateway', 'access'),
    ]
    if features == 'full':
        services += [('workspace-service', 'workspace'), ('experiment-service', 'experiment')]
    for service, domain in services:
        name = service.removesuffix('-service') if service != 'resource-worker' else 'resource'
        outgoing = 'labweaver-' + name
        database = (
            'postgresql://lw_' + domain + '_runtime:' + urllib.parse.quote(account['roles']['lw_' + domain + '_runtime'], safe='')
            + '@business-db-rw.' + ns + '.svc:5432/labweaver?sslmode=verify-full&sslrootcert=/run/database/ca.crt'
        )
        files = {'database-url': database, 'service-client-secret': clients[outgoing], 'ca.pem': trust}
        settings = {
            'bindAddress': '0.0.0.0:8443',
            'issuer': issuer,
            'allowedClientIds': interactive,
            'jwtAlgorithms': ['RS256'],
            'caSecretRef': base + 'ca.pem',
            'certificateSecretRef': '/run/tls/tls.crt',
            'privateKeySecretRef': '/run/tls/tls.key',
            'databaseUrlSecretRef': base + 'database-url',
            'migrationsRoot': '/workspace/migrations',
        }
        if domain == 'resource':
            if routing is not None:
                settings['routingSample'] = routing
            robot = json.loads((private / 'v3-registry-robot.json').read_text())
            files.update({
                'kubeconfig': yaml.safe_dump(kubeconfig),
                's3-access-key': account['s3Access'],
                's3-secret-key': account['s3Secret'],
                'resource-keyring': identity['resourceSecretKey'],
                'idempotency-hmac-key': identity['resourceIdempotencyKey'],
                'harbor-username': robot['username'],
                'harbor-password': robot['password'],
            })
            if features == 'full':
                # M10 experiment network: the tailnet loop needs the stage
                # access block, the Headscale API and the router key Secret.
                api_key = json.loads((private / ('headscale-api-key-' + stage + '.json')).read_text())['key']
                files['headscale-api-key'] = api_key
                settings['access'] = {
                    'network': site.access_network(stage),
                    'headscaleApi': 'https://' + site.vpn(stage) + '/api/v1/',
                    'headscaleApiKeySecretRef': base + 'headscale-api-key',
                    'apiKeySecretNamespace': ns,
                    'apiKeySecretName': 'resource-service-configuration',
                    'apiKeySecretKey': 'headscale-api-key',
                    'vpnNamespace': ns + '-vpn',
                    'routerSecret': 'lw-tailnet-router-key',
                    'routerSecretKey': 'authkey',
                    'baseDomain': 'labweaver.internal' if stage == 'prod' else stage + '.labweaver.internal',
                    'internalBase': service_url('resource-service'),
                }
            files['restic-password'] = credentials('backup-restic', lambda: {'password': secrets.token_urlsafe(32)})['password']
            settings.update({
                'serviceClientId': outgoing,
                'serviceClientSecretRef': base + 'service-client-secret',
                'allowedServiceClientIds': ['labweaver-sandbox', 'labweaver-workspace', 'labweaver-supervisor', 'labweaver-experiment', 'labweaver-access-gateway'],
                'gatewayClientIds': ['labweaver-access-gateway'],
                'supervisorBase': service_url('supervisor-service'),
                'experimentBase': service_url('experiment-service'),
                'scenarios': {
                    'labweaver-sandbox': {
                        'ownerService': 'sandbox',
                        'baseUrl': service_url('sandbox-service'),
                        'audience': 'labweaver-sandbox',
                        'operationPath': '/api/v1/sandboxes/operations/{id}',
                    },
                    'labweaver-workspace': {
                        'ownerService': 'workspace',
                        'baseUrl': service_url('workspace-service'),
                        'audience': 'labweaver-workspace',
                        'operationPath': '/internal/v1/workspaces/operations/{id}',
                    },
                },
                'stage': stage,
                'clusterId': identity['clusterId'],
                'kubeconfigSecretRef': base + 'kubeconfig',
                'apiServer': 'https://kubernetes.default.svc:443',
                'accessBaseUrl': portal,
                'network': network,
                'platformEndpoints': [],
                'stagingDirectory': '/tmp/artifact-staging',
                'prometheusBase': 'http://monitoring-kube-prometheus-prometheus.lw-monitoring.svc:9090/',
                's3': {
                    'binding': ns + '-artifacts',
                    'endpoint': 'https://minio.' + ns + '.svc:9000',
                    'bucket': ARTIFACT_STORE['bucket'],
                    'region': 'us-east-1',
                    'objectPrefix': ARTIFACT_STORE['objectPrefix'],
                    'uploadTtlSeconds': 300,
                    'maxObjectBytes': ARTIFACT_STORE['maxObjectBytes'],
                    'forcePathStyle': True,
                    'caBundleFile': base + 'ca.pem',
                },
                's3AccessKeySecretRef': base + 's3-access-key',
                's3SecretKeySecretRef': base + 's3-secret-key',
            })
            settings.update({
                'workspaceStorageClass': 'lw-rawfile',
                'networkVolumeStorageClass': 'lw-nfs-data',
                'vmDiskStorageClass': 'lw-nfs-data',
                'toolboxImage': images['toolbox'],
                'taskIoImage': images['task-io'],
                'buildkitImage': images['buildkit'],
                'dockerMirror': 'docker-mirror.lw-registry.svc:5000',
                # The local model service (qengine) reaches Workspace agents only
                # through the workspace-agent egress policy's platformModelEndpoint
                # rule, compiled to this address's /32.
                'modelEndpoints': [{'name': 'qengine', 'address': '49.52.27.63', 'port': 8080}],
                'builtinImages': builtin_images,
                'projectDefaults': PROJECT_DEFAULTS,
                # The pause image a classroom reservation hold runs. It is not built by
                # this repository, so it comes from the version lock rather than the
                # release receipt; the worker refuses an unpinned reference.
                'reservationHoldPause': lock['platform_container_images']['reservation_hold_pause'],
                # M12 per-Volume backups: the worker copies these settings into
                # each project namespace and runs the locked restic image against
                # a read-only claim mount, writing under backups/projects/.
                'resticImage': lock['platform_container_images']['restic'],
                'backupS3': {'endpoint': 'https://minio.' + ns + '.svc:9000', 'bucket': BACKUP_STORE['bucket']},
                'resticPasswordSecretRef': base + 'restic-password',
                # The Trivy image the Resource worker runs for VM disk scans. It is
                # not built by this repository, so it comes from the version lock;
                # the worker treats an empty value as "scanning disabled".
                'vmScanImage': lock['platform_container_images']['trivy'],
                'nodeAdmin': node_admin_stage == stage,
                'nodeAdminStage': node_admin_stage,
                'secretKeyringRef': base + 'resource-keyring',
                'activeSecretKeyId': 'v1',
                'idempotencyHmacKeyRef': base + 'idempotency-hmac-key',
                'harbor': {
                    'base': 'https://' + site.registry + '/',
                    'catalogRepository': 'labweaver/catalog',
                    'usernameSecretRef': base + 'harbor-username',
                    'passwordSecretRef': base + 'harbor-password',
                },
            })
            settings['s3']['presignEndpoint'] = 'https://' + profile['minio']['publicHostname']
            if features == 'full':
                settings['scenarios']['labweaver-experiment'] = {
                    'ownerService': 'experiment',
                    'baseUrl': service_url('experiment-service'),
                    'audience': 'labweaver-experiment',
                    'operationPath': '/api/v1/experiments/operations/{id}',
                }
        elif domain == 'sandbox':
            files.update({'sandbox-keyring': identity['sandboxSecretKey'], 'idempotency-hmac-key': identity['sandboxIdempotencyKey']})
            settings.update({
                'serviceClientId': outgoing,
                'serviceClientSecretRef': base + 'service-client-secret',
                'allowedServiceClientIds': ['labweaver-resource', 'labweaver-supervisor', 'labweaver-access-gateway'],
                'resourceServiceClientIds': ['labweaver-resource'],
                'supervisorBase': service_url('supervisor-service'),
                'resourceBase': service_url('resource-service'),
                'publicBase': portal,
                'internalBase': service_url('sandbox-service'),
                'defaultClusterId': identity['clusterId'],
                'builtinProfiles': builtin_profiles,
                'secretKeyringRef': base + 'sandbox-keyring',
                'activeSecretKeyId': 'v1',
                'idempotencyHmacKeyRef': base + 'idempotency-hmac-key',
            })
        elif domain == 'platform':
            files['keycloak-admin-client-secret'] = clients['labweaver-supervisor-admin']
            settings.update({
                'allowedServiceClientIds': ['labweaver-resource', 'labweaver-sandbox', 'labweaver-workspace', 'labweaver-access-gateway', 'labweaver-alertmanager', 'labweaver-experiment'],
                'operationSources': {'labweaver-resource': 'resource', 'labweaver-sandbox': 'sandbox'},
                'resourceServiceClientId': 'labweaver-resource',
                'keycloakAdminBase': site.keycloak_admin_base(stage),
                'keycloakAdminClientId': 'labweaver-supervisor-admin',
                'keycloakAdminSecretRef': base + 'keycloak-admin-client-secret',
                'credentialDirectory': '/var/lib/labweaver/supervisor-credentials',
            })
            # Outgoing Supervisor -> Resource calls (POST /internal/v1/subjects/offboard) and portal links in mail.
            settings.update({
                'serviceClientId': outgoing,
                'serviceClientSecretRef': base + 'service-client-secret',
                'resourceBase': service_url('resource-service'),
                'publicBase': portal,
                # Only the stage holding `lw-node-admin` gets the node-admin
                # allowlist role; every other stage stays a plain application
                # stage and its Supervisor rejects node operations closed.
                'platformStage': 'node_admin' if node_admin_stage == stage else stage,
            })
            if features == 'full':
                settings['operationSources'].update({
                    'labweaver-workspace': 'workspace',
                    'labweaver-experiment': 'experiment',
                })
            smtp = smtp_settings(config, site, stage, private)
            if smtp:
                files['smtp-password'] = smtp['password']
                settings['smtp'] = supervisor_smtp(smtp, base + 'smtp-password')
            directory = json.loads((private / ('directory-client-' + stage + '.json')).read_text())
            files['directory-client-secret'] = directory['clientSecret']
            files['credential-keyring'] = identity['credentialKey']
            settings.update({
                'directoryClientId': directory['clientId'],
                'directorySecretRef': base + 'directory-client-secret',
                'credentialKeyringSecretRef': base + 'credential-keyring',
                'activeCredentialKeyId': 'v1',
            })
        elif domain == 'experiment':
            # M11 teaching: the service reaches Resource for pools and tasks, the
            # Supervisor for organizations, projects and notices, and the
            # Workspace service for pi sessions.
            settings.update({
                'serviceClientId': outgoing,
                'serviceClientSecretRef': base + 'service-client-secret',
                'allowedServiceClientIds': [
                    'labweaver-workspace', 'labweaver-resource',
                    'labweaver-supervisor', 'labweaver-access-gateway',
                ],
                'resourceServiceClientId': 'labweaver-resource',
                'workspaceServiceClientId': 'labweaver-workspace',
                'supervisorBaseUrl': service_url('supervisor-service'),
                'resourceBaseUrl': service_url('resource-service'),
                'workspaceBaseUrl': service_url('workspace-service'),
            })
        elif domain == 'workspace':
            # The Agent image profile is a protected deployment input: Resource owns
            # the image id that a ContainerProfile must reference.
            pi_profile = json.loads((private / ('workspace-pi-profile-' + stage + '.json')).read_text())
            settings.update({
                'clientId': outgoing,
                'clientSecretRef': base + 'service-client-secret',
                'allowedServiceClientIds': [
                    'labweaver-experiment', 'labweaver-resource',
                    'labweaver-supervisor', 'labweaver-access-gateway',
                ],
                'resourceClientId': 'labweaver-resource',
                'continuationSources': {'labweaver-experiment': service_url('experiment-service')},
                'supervisorBase': service_url('supervisor-service'),
                'resourceBase': service_url('resource-service'),
                'apiBase': portal,
                'piProfile': pi_profile,
            })
        else:
            files.update({'browser-client-secret': clients['labweaver-web'], 'session-keyring': identity['sessionKey']})
            # /api/v1/terminals: the gateway's terminal handoff resolves its Resource upstream by this prefix.
            # M9 resource governance: pools, requests, reservations and billing.
            resource_prefixes = [
                '/api/v1/resources', '/api/v1/clusters', '/api/v1/artifacts',
                '/api/v1/egress-policies', '/api/v1/admin/egress-policies',
                '/api/v1/images', '/api/v1/admin/images',
                '/api/v1/admin/nodes', '/api/v1/node-groups', '/api/v1/admin/queues',
                '/api/v1/project-limits', '/api/v1/admin/project-limits',
                '/api/v1/admin/course-limits',
                '/api/v1/consoles', '/api/v1/tunnels', '/api/v1/terminals',
                '/api/v1/pools', '/api/v1/resource-requests', '/api/v1/reservations',
                '/api/v1/admin/credits', '/api/v1/admin/rates',
                '/api/v1/admin/billing-settings', '/api/v1/billing',
                '/api/v1/admin/usage',
                '/api/v1/me/devices', '/api/v1/admin/devices',
                '/mcp/resources', '/.well-known/oauth-protected-resource/mcp/resources',
            ]
            sandbox_prefixes = [
                '/api/v1/sandboxes', '/api/v1/sandbox-profiles',
                '/api/v1/sandbox-usage', '/api/v1/admin/sandbox-usage',
                '/mcp/sandbox', '/.well-known/oauth-protected-resource',
            ]
            # /api/v1/me/tokens[/...] is served by the gateway itself before this routing table.
            # M9 organization usage. The gateway selects the longest matching
            # prefix, so this never shadows `/api/v1/admin/organizations`.
            supervisor_prefixes = [
                '/api/v1/projects', '/api/v1/admin/clients', '/api/v1/directory',
                '/api/v1/admin/accounts', '/api/v1/admin/organizations',
                '/api/v1/admin/policies', '/api/v1/policies',
                '/api/v1/notifications', '/api/v1/announcements', '/api/v1/admin/announcements',
                '/api/v1/admin/audit', '/api/v1/me', '/api/v1/site', '/api/v1/admin/site-settings',
                '/api/v1/user-operations',
                '/api/v1/admin/ops',
                '/api/v1/feedback', '/api/v1/admin/feedback',
                '/api/v1/organizations',
            ]
            # The gateway selects the longest matching prefix, so the workspace and
            # experiment trees never shadow the supervisor's `/api/v1/admin/...`.
            workspace_prefixes = [
                '/api/v1/workspaces', '/api/v1/templates',
                '/api/v1/pi-sessions', '/mcp/workspaces',
                '/.well-known/oauth-protected-resource/mcp/workspaces',
            ]
            experiment_prefixes = [
                '/api/v1/courses', '/api/v1/experiments', '/api/v1/assignments',
                '/api/v1/submissions', '/api/v1/evaluations', '/api/v1/appeals',
            ]
            routes = [
                ('supervisor-service', 'labweaver-supervisor', supervisor_prefixes),
                ('resource-service', 'labweaver-resource', resource_prefixes),
                ('sandbox-service', 'labweaver-sandbox', sandbox_prefixes),
            ]
            if features == 'full':
                routes += [
                    ('workspace-service', 'labweaver-workspace', workspace_prefixes),
                    ('experiment-service', 'labweaver-experiment', experiment_prefixes),
                ]
            # M12 real client IP (plan 4.3): the public listener requires a PROXY
            # v2 preamble from the host-networked public entry on the
            # control plane and reports the parsed
            # client address in audit and session records; connections that do
            # not start with a valid PROXY v2 header from a trusted peer are
            # closed. 8443 keeps serving in-cluster callers and the shared
            # Gateway's TLS passthrough unchanged.
            settings.update({
                'publicBindAddress': '0.0.0.0:8444',
                'trustedProxyCidrs': [site.local_node['address'] + '/32'],
            })
            settings.update({
                'portalOrigin': portal,
                'browserClientId': 'labweaver-web',
                'browserClientSecretRef': base + 'browser-client-secret',
                'serviceClientId': outgoing,
                'serviceClientSecretRef': base + 'service-client-secret',
                'sessionKeyringSecretRef': base + 'session-keyring',
                'activeSessionKeyId': 'v1',
                'sessionTtlSeconds': 14400,
                'sessionIdleSeconds': 1800,
                'routes': [
                    {'prefixes': prefixes, 'baseUrl': service_url(upstream), 'audience': audience, 'enabled': True}
                    for upstream, audience, prefixes in routes
                ],
            })
            # Personal access tokens (code + PKCE client) and the cached Supervisor consent check.
            settings.update({'patClientId': PAT_CLIENT, 'supervisorBase': service_url('supervisor-service'), 'consentCacheSeconds': 60})
            settings['web'] = {'upstream': 'https://web.' + ns + '.svc:8080/', 'caFile': base + 'ca.pem'}
        files['config.yaml'] = yaml.safe_dump(settings, sort_keys=False)
        path = private / (service + '-' + stage + '-config.json')
        save(path, files)
        sources[service] = files
    if stage != 'prod':
        sources['verification'] = {
            **sources['resource-service'],
            'directory-client-secret': sources['supervisor-service']['directory-client-secret'],
            'keycloak-admin-client-secret': clients['labweaver-supervisor-admin'],
            'sandbox-client-secret': clients['labweaver-sandbox'],
        }
        verification_settings = yaml.safe_load(sources['verification']['config.yaml'])
        verification_settings['workerServiceAccount'] = 'test-runner'
        verification_settings['workerLeaseName'] = 'test-resource-' + uuid.uuid4().hex
        # The acceptance worker has no RoleBinding in project namespaces, so it
        # must not try to reconcile per-Volume backup CronJobs there.
        for key in ('resticImage', 'backupS3', 'resticPasswordSecretRef'):
            verification_settings.pop(key, None)
        sources['verification'].pop('restic-password', None)
        sources['verification']['config.yaml'] = yaml.safe_dump(verification_settings, sort_keys=False)
    return sources
