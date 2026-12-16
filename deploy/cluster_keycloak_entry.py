"""Shared Keycloak PROXY listener: restrict the existing VIP without rolling identity."""
import hashlib
import http.client
import json
import socket
import ssl
import time
from datetime import datetime

import cluster_entry as entry
import cluster_keycloak_workload as workload

NAMESPACE = 'lw-identity'
SERVICE = 'keycloak-public'
POLICY = 'keycloak-public-proxy'
MANAGER = 'lw-v3-bootstrap'
OWNER = 'v3-bootstrap'
ACTIONS = ('entry-keycloak-check', 'entry-keycloak-prepare', 'entry-keycloak-rollback', *workload.ACTIONS)


def policy(source):
    # hostNetwork HAProxy is a node identity, not an endpoint in its Pod namespace.
    # Never let an additive KNP grant Pods access to the unsigned PROXY preamble.
    ports = [{'ports': [{'port': '8443', 'protocol': 'TCP'}]}]
    return {'apiVersion': 'cilium.io/v2', 'kind': 'CiliumNetworkPolicy',
            'metadata': {'namespace': NAMESPACE, 'name': POLICY, 'annotations': {'labweaver.io/managed-by': OWNER}},
            'spec': {'endpointSelector': {'matchLabels': {'app': 'keycloak'}},
                     'ingress': [{'fromCIDR': [source + '/32'], 'toPorts': ports}],
                     'ingressDeny': [{'fromEndpoints': [{'matchExpressions': [
                         {'key': 'k8s:io.kubernetes.pod.namespace', 'operator': 'Exists'}]}], 'toPorts': ports},
                                     {'fromEntities': ['world', 'ingress'], 'toPorts': ports}]}}


def check_policy(obj, source, ready=True):
    if (not obj or obj['metadata'].get('annotations', {}).get('labweaver.io/managed-by') != OWNER
            or obj['metadata'].get('deletionTimestamp') or obj.get('specs') or obj.get('spec') != policy(source)['spec']):
        raise ValueError('missing or divergent Keycloak source fence')
    if ready and not any(c['type'] == 'Valid' and c['status'] == 'True'
                         for c in obj.get('status', {}).get('conditions', [])):
        raise ValueError('Keycloak source fence not validated by Cilium')


def service_changes(service, vip, source, *, rollback=False):
    """Only transition the reviewed legacy or already-restricted Service in place.

    A rollback reverts the Local routing decision, NOT the security controls.
    Cluster still uses the entry /32; it cannot pass the release gate.
    """
    meta, spec = service['metadata'], service['spec']
    ann = meta.get('annotations', {})
    cidr = source + '/32'
    assigned = service.get('status', {}).get('loadBalancer', {}).get('ingress', [])
    ports = spec.get('ports', [])
    if (meta['name'] != SERVICE or meta['namespace'] != NAMESPACE or meta.get('deletionTimestamp')
            or ann.get('labweaver.io/managed-by') != OWNER or ann.get('metallb.io/loadBalancerIPs') != vip
            or ann.get('service.cilium.io/src-ranges-policy', 'allow') != 'allow'
            or spec.get('type') != 'LoadBalancer' or spec.get('selector') != {'app': 'keycloak'}
            or [i.get('ip') for i in assigned] != [vip] or spec.get('externalIPs') or spec.get('loadBalancerIP', vip) != vip
            or spec.get('internalTrafficPolicy', 'Cluster') != 'Cluster'
            or spec.get('externalTrafficPolicy') not in ('Local', 'Cluster')
            or spec.get('loadBalancerSourceRanges', []) not in ([], [cidr]) or len(ports) != 1
            or {k: v for k, v in ports[0].items() if k != 'nodePort'} != {
                'name': 'https', 'port': 443, 'targetPort': 8443, 'protocol': 'TCP'}):
        raise ValueError('unexpected Keycloak VIP, exposure, selector or target; refusing to repurpose it')
    changes = []
    if spec.get('loadBalancerSourceRanges') != [cidr]:
        changes.append({'op': 'add', 'path': '/spec/loadBalancerSourceRanges', 'value': [cidr]})
    if spec.get('allocateLoadBalancerNodePorts') is not False:
        changes.append({'op': 'add', 'path': '/spec/allocateLoadBalancerNodePorts', 'value': False})
    if ports[0].get('nodePort'):
        changes.append({'op': 'remove', 'path': '/spec/ports/0/nodePort'})
    if rollback and changes:
        raise ValueError('rollback requires the restricted Service; never restore a forwarding NodePort')
    target = 'Cluster' if rollback else 'Local'
    if spec['externalTrafficPolicy'] != target:
        changes.append({'op': 'replace', 'path': '/spec/externalTrafficPolicy', 'value': target})
        # Kubernetes allocates a health-only port in Local mode. Do not
        # confuse that port with a traffic-forwarding spec.ports[].nodePort.
        if rollback and spec.get('healthCheckNodePort'):
            changes.append({'op': 'remove', 'path': '/spec/healthCheckNodePort'})
    return changes


def discovery(site):
    # Real HAProxy SNI path; no manufactured source address, forwarded HTTP
    # headers, tokens, redirect following or credentials. Independent of realms
    # that may not have been bootstrapped yet.
    source = site.local_node['address']
    with socket.create_connection((source, 443), timeout=8, source_address=(source, 0)) as stream:
        with ssl.create_default_context().wrap_socket(stream, server_hostname=site.keycloak) as tls:
            tls.sendall(('GET /realms/master/.well-known/openid-configuration HTTP/1.1\r\nHost: '
                         + site.keycloak + '\r\nConnection: close\r\n\r\n').encode())
            with http.client.HTTPResponse(tls) as response:
                response.begin()
                if response.status != 200 or json.loads(response.read(131072)).get('issuer') != site.identity_url + '/realms/master':
                    raise ValueError('Keycloak TLS discovery via the retained public entry failed')


def check_services(services, labels):
    internal = False
    for service in services:
        if service['metadata']['name'] == SERVICE:
            continue
        spec = service['spec']
        selector = spec.get('selector')
        if selector and all(labels.get(key) == value for key, value in selector.items()):
            if spec['type'] != 'ClusterIP' or spec.get('externalIPs'):
                raise ValueError('a second externally exposed Service selects Keycloak')
            if service['metadata']['name'] == 'keycloak':
                internal = any(p['port'] == 8443 and p.get('protocol') == 'TCP'
                               and p['targetPort'] in ('https', 8443) for p in spec['ports'])
    if not internal:
        raise ValueError('the internal Keycloak HTTPS Service must be retained')


def inspect(get, kubectl, site, vip, layouts):
    source = site.local_node['address']
    cilium = get('configmap', 'cilium-config', 'kube-system')['data']
    if (cilium.get('policy-cidr-match-mode') != 'nodes' or cilium.get('kube-proxy-replacement') != 'true'
            or cilium.get('enable-policy') not in ('default', 'always')):
        raise ValueError('Keycloak requires Cilium node CIDR matching and kube-proxy replacement')
    deployment = get('deployment', 'keycloak', NAMESPACE)
    if not deployment:
        raise ValueError('missing Keycloak Deployment')
    workload.mode(deployment, layouts)
    pod = deployment['spec']['template']
    check_services(json.loads(kubectl('-n', NAMESPACE, 'get', 'services', '-o', 'json'))['items'], pod['metadata']['labels'])
    service = get('service', SERVICE, NAMESPACE)
    if not service:
        raise ValueError('existing Keycloak public VIP required')
    service_changes(service, vip, source)
    fence = get('ciliumnetworkpolicy', POLICY, NAMESPACE)
    if fence:
        check_policy(fence, source)
    return service, fence, deployment


def revision(service, fence, source, vip):
    meta = service['metadata']
    material = [service['spec'], source, vip, policy(source)['spec']]
    if fence:
        material.extend([fence['metadata']['uid'], fence['metadata']['resourceVersion']])
    checksum = hashlib.sha256(json.dumps(material, sort_keys=True).encode()).hexdigest()
    return ':'.join((meta['uid'], meta['resourceVersion'], checksum))


def _pod_ready(pod, min_ready_seconds, now):
    metadata, status = pod.get('metadata', {}), pod.get('status', {})
    if metadata.get('deletionTimestamp') or status.get('phase') != 'Running':
        return False
    condition = next((item for item in status.get('conditions', [])
                      if item.get('type') == 'Ready' and item.get('status') == 'True'), None)
    if not condition or not condition.get('lastTransitionTime'):
        return False
    try:
        ready_at = datetime.fromisoformat(condition['lastTransitionTime'].replace('Z', '+00:00'))
    except ValueError:
        return False
    return now - ready_at.timestamp() >= min_ready_seconds


def wait_ready(get, kubectl, layouts, written, target, *, timeout=600, interval=1,
               monotonic=None, sleep=None, now=None):
    """Wait for the target Pod, not only stale Deployment status, to satisfy minReadySeconds."""
    monotonic = monotonic or time.monotonic
    sleep = sleep or time.sleep
    now = now or time.time
    deadline = monotonic() + timeout
    while True:
        deployment = get('deployment', workload.NAME, NAMESPACE)
        if deployment is not None:
            metadata = deployment.get('metadata', {})
            if (metadata.get('uid') != written['metadata']['uid']
                    or metadata.get('generation') != written['metadata']['generation']):
                raise ValueError('identity rollout was superseded during readiness wait')
            if (workload.mode(deployment, layouts) != target
                    or not workload.guarded(deployment['spec'], layouts)):
                raise ValueError('identity rollout changed layout during readiness wait')
            if workload.ready(deployment):
                pods = json.loads(kubectl(
                    '-n', NAMESPACE, 'get', 'pods', '-o', 'json'))['items']
                selector = deployment['spec'].get('selector', {}).get('matchLabels', {})
                owned = [pod for pod in pods
                         if not pod.get('metadata', {}).get('deletionTimestamp')
                         and all(pod.get('metadata', {}).get('labels', {}).get(key) == value
                                 for key, value in selector.items())]
                min_ready = int(deployment['spec'].get('minReadySeconds', 0))
                if selector and len(owned) == 1 and _pod_ready(owned[0], min_ready, now()):
                    return deployment
        if monotonic() >= deadline:
            raise ValueError('identity rollout did not stay ready for minReadySeconds')
        sleep(interval)


def require_ready(get, kubectl, site, vip, layouts, *, preserve_legacy=False):
    service, fence, deployment = inspect(get, kubectl, site, vip, layouts)
    if not workload.ready(deployment):
        raise ValueError('identity rollout incomplete')
    if workload.mode(deployment, layouts) == 'legacy':
        if not preserve_legacy:
            raise ValueError('upgrade the shared identity TCP peer guard before release or portal cutover')
        discovery(site)
        return
    source = site.local_node['address']
    check_policy(fence, source)
    if service_changes(service, vip, source):
        raise ValueError('prepare the shared Keycloak VIP before release or a forward portal switch')
    discovery(site)


def create_fence(kubectl, source, dry):
    obj = json.loads(kubectl('create', *(['--dry-run=server'] if dry else []), '-f', '-', '-o', 'json',
                             data=json.dumps(policy(source)).encode()))
    check_policy(obj, source, ready=False)
    if not dry:
        kubectl('-n', NAMESPACE, 'wait', 'ciliumnetworkpolicy/' + POLICY, '--for=condition=Valid', '--timeout=60s')


def bootstrap_fence(get, kubectl, source):
    """First installation only, before the identity workload exists."""
    fence = get('ciliumnetworkpolicy', POLICY, NAMESPACE)
    if not fence:
        create_fence(kubectl, source, True)
        create_fence(kubectl, source, False)
        fence = get('ciliumnetworkpolicy', POLICY, NAMESPACE)
    check_policy(fence, source)


def reconcile(action, approved, identity_revision, site, vip, layouts, get, kubectl, unchanged):
    source = site.local_node['address']
    service, fence, deployment = inspect(get, kubectl, site, vip, layouts)
    mode = workload.mode(deployment, layouts)
    observed = revision(service, fence, source, vip)
    deployment_revision = workload.revision(deployment, layouts)
    preview = action == 'entry-keycloak-check'
    rollback = action == 'entry-keycloak-rollback'
    if not preview and (action not in ACTIONS or approved != observed):
        raise ValueError('Keycloak Service or source fence changed since approval')
    changes = service_changes(service, vip, source, rollback=rollback)
    if action in workload.ACTIONS:
        if identity_revision != deployment_revision or changes or not fence:
            raise ValueError('identity transition requires the approved Deployment and protected Local VIP')
        target = 'relay' if action == 'entry-keycloak-upgrade' else 'legacy'
        workload.transition(deployment, layouts, target, kubectl, preview=True)
        if target == 'relay':
            discovery(site)
        unchanged()
        current, installed, live = inspect(get, kubectl, site, vip, layouts)
        if (revision(current, installed, source, vip) != observed
                or workload.revision(live, layouts) != deployment_revision):
            raise ValueError('identity or network revision changed after dry-run')
        written = workload.transition(deployment, layouts, target, kubectl, preview=False)
        # A failed new Pod must leave the old Pod serving. Restoration
        # is a separately approved action, never a timeout fallback.
        kubectl('-n', NAMESPACE, 'rollout', 'status', 'deployment/keycloak', '--timeout=10m')
        wait_ready(get, kubectl, layouts, written, target)
        unchanged()
        current, installed, live = inspect(get, kubectl, site, vip, layouts)
        if (live['metadata']['uid'] != written['metadata']['uid']
                or live['metadata']['generation'] != written['metadata']['generation']
                or not workload.ready(live) or workload.mode(live, layouts) != target
                or not workload.guarded(live['spec'], layouts)
                or not installed or installed['metadata']['uid'] != fence['metadata']['uid']
                or current['metadata']['uid'] != service['metadata']['uid'] or service_changes(current, vip, source)):
            raise ValueError('identity rollout was superseded or is not fully ready')
        discovery(site)
        print(json.dumps({'keycloakRevision': revision(current, installed, source, vip),
                          'identityRevision': workload.revision(live, layouts), 'identityMode': target,
                          'keycloakProtected': target == 'relay'}))
        return

    def update(dry, operations, reverse):
        patch = json.dumps(entry.patch(service, operations)).encode()
        response = json.loads(kubectl('-n', NAMESPACE, 'patch', 'service', SERVICE, '--type=json',
                                      '--field-manager=' + MANAGER, '--patch-file=/dev/stdin', '-o', 'json',
                                      *(['--dry-run=server'] if dry else []), data=patch))
        if (response['metadata']['uid'] != service['metadata']['uid']
                or service_changes(response, vip, source, rollback=reverse)):
            raise ValueError('API did not preserve the restricted Keycloak Service contract')
        return response

    if changes:
        update(True, changes, rollback)
    elif preview:
        update(True, service_changes(service, vip, source, rollback=True), True)
    if not fence:
        create_fence(kubectl, source, True)
    unchanged()
    if preview:
        # A degraded VIP must still yield the observed revision for an
        # authorized recovery, but never masquerade as a passing check.
        plan = {'keycloakRevision': observed, 'keycloakProtected': False,
                'identityRevision': deployment_revision, 'identityMode': mode,
                'identityReady': workload.ready(deployment), 'identityAction': None,
                'createFence': not fence, 'patchFields': [op['path'] for op in changes]}
        if mode == 'legacy' and plan['identityReady']:
            workload.transition(deployment, layouts, 'relay', kubectl, preview=True)
            plan['identityAction'] = 'entry-keycloak-upgrade'
        elif mode == 'relay' and workload.PREVIOUS in deployment['metadata']['annotations']:
            workload.transition(deployment, layouts, 'legacy', kubectl, preview=True)
            plan['identityAction'] = 'entry-keycloak-restore'
        try:
            discovery(site)
            plan['keycloakProtected'] = bool(fence) and not changes and mode == 'relay' and plan['identityReady']
        finally:
            print(json.dumps(plan), flush=True)
        return
    if not rollback:
        if not workload.ready(deployment):
            raise ValueError('Keycloak must be fully ready before changing its VIP')
        discovery(site)
    unchanged()
    current, installed, live = inspect(get, kubectl, site, vip, layouts)
    if (revision(current, installed, source, vip) != observed
            or workload.revision(live, layouts) != deployment_revision):
        raise ValueError('Keycloak approval changed during preflight')
    # First close the externally routable NodePort and constrain the LB, then
    # install both Pod allow/deny rules atomically. Never open a compensating
    # hole on errors; re-inspect the current revision for controlled recovery.
    if rollback and not fence:
        # An interrupted first prepare may have closed the LB but not yet
        # created the Pod fence. Restore isolation before routing back.
        create_fence(kubectl, source, False)
        unchanged()
    written = update(False, changes, rollback) if changes else service
    if not rollback and not fence:
        unchanged()
        create_fence(kubectl, source, False)
    unchanged()
    current, installed, live = inspect(get, kubectl, site, vip, layouts)
    if (current['metadata']['uid'] != written['metadata']['uid'] or service_changes(current, vip, source, rollback=rollback)
            or workload.revision(live, layouts) != deployment_revision
            or not installed or (fence and installed['metadata']['uid'] != fence['metadata']['uid'])):
        raise ValueError('Keycloak protection changed during reconciliation')
    discovery(site)
    print(json.dumps({'keycloakRevision': revision(current, installed, source, vip), 'identityMode': mode,
                      'keycloakProtected': not rollback and mode == 'relay' and workload.ready(live)}))
