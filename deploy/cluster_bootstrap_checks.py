#!/usr/bin/env python3
"""Acceptance checks for the real bootstrap; no application images or credentials printed."""
import copy
import hashlib
import json
import os
from pathlib import Path
import subprocess
import time
import socket
import urllib.error
import urllib.parse
import urllib.request
import uuid


def wait_forwarded_port(forward, port, seconds=60):
    """Block until `kubectl port-forward` accepts connections on 127.0.0.1:port.

    The forward needs a moment to reach the pod; a client that probes it before it
    listens sees 'connection refused'. A forward that exited raises with its status.
    """
    until = time.monotonic() + seconds
    while True:
        if forward.poll() is not None:
            raise RuntimeError('kubectl port-forward exited with status ' + str(forward.returncode) + ' before listening on ' + str(port))
        with socket.socket() as probe:
            probe.settimeout(1)
            if probe.connect_ex(('127.0.0.1', port)) == 0:
                return
        if time.monotonic() >= until:
            raise RuntimeError('kubectl port-forward did not listen on ' + str(port) + ' within ' + str(seconds) + 's')
        time.sleep(0.5)


# Node names, addresses, roles, data-disk UUID and VFIO device come from the deployment-site file.
NESTED_SYSCALLS = ['unshare', 'setns', 'mount', 'umount2', 'pivot_root', 'keyctl', 'add_key', 'request_key', 'clone', 'clone3',
                   'sethostname', 'setdomainname', 'fsopen', 'fsconfig', 'fsmount', 'fspick', 'move_mount', 'open_tree', 'mount_setattr', 'umount']


def save_evidence(private, name, evidence):
    path = private / name
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, 'w') as stream:
        json.dump(evidence, stream, indent=2)


def ssh(node, *command):
    return subprocess.check_output(['ssh', '-o', 'BatchMode=yes', node['user'] + '@' + node['address'], *command], text=True)


def verify_platform(kubectl, get, apply, wait, private, stage, image, lock, site, mutate):
    """M1 foundation: RuntimeClasses, node profiles/labels, storage, Kueue, GPU plugin, docker mirror."""
    ns = 'lw-' + stage
    evidence = {'stage': stage}
    expected = {'labweaver-user': ('labweaver-user', {'labweaver.io/user-runtime': 'true'}),
                'labweaver-privileged': ('labweaver-privileged', {'labweaver.io/user-runtime': 'true'}),
                'labweaver-task': ('labweaver-task', {'labweaver.io/runsc-verified': 'true'})}
    evidence['runtimeClasses'] = {}
    for name, (handler, selector) in expected.items():
        runtime = get('runtimeclass', name)
        if not runtime or runtime['handler'] != handler or runtime.get('scheduling', {}).get('nodeSelector') != selector:
            raise ValueError('RuntimeClass ' + name + ' handler/selector differs from the plan')
        evidence['runtimeClasses'][name] = runtime['metadata']['uid']
    nodes = {n['metadata']['name']: n for n in json.loads(kubectl('get', 'nodes', '-o', 'json'))['items']}
    evidence['nodes'] = {}
    profiles = set()
    workers = {node['name']: node for node in site.workers}
    gpu_nodes = {node['name'] for node in site.role('gpu')}
    for name, node in workers.items():
        labels = nodes[name]['metadata']['labels']
        if labels.get('labweaver.io/user-runtime') != 'true' or not labels.get('labweaver.io/node-group'):
            raise ValueError(name + ' lacks user-runtime/node-group labels')
        if (labels.get('labweaver.io/gpu-node') == 'true') != (name in gpu_nodes):
            raise ValueError(name + ' gpu-node label does not match the site gpu role')
        seccomp = json.loads(ssh(node, 'sudo', '-n', 'cat', '/var/lib/kubelet/seccomp/labweaver/user-nested.json'))
        if not any(rule['action'] == 'SCMP_ACT_ALLOW' and sorted(rule['names']) == sorted(NESTED_SYSCALLS) for rule in seccomp['syscalls']):
            raise ValueError(name + ' user-nested seccomp profile lacks the nested-namespace allow rule')
        profiles.add(json.dumps(seccomp, sort_keys=True))
        loaded = ssh(node, 'sudo', '-n', 'cat', '/sys/kernel/security/apparmor/profiles').splitlines()
        if 'labweaver-user-nested (enforce)' not in loaded:
            raise ValueError(name + ' AppArmor profile labweaver-user-nested is not loaded in enforce mode')
        evidence['nodes'][name] = {k: v for k, v in labels.items() if k.startswith(('labweaver.io/', 'nvidia.com/'))}
    if len(profiles) != 1:
        raise ValueError('workers carry different user-nested seccomp profiles')
    data_node = site.data_disk_node
    mount = ssh(data_node, 'findmnt', '-n', '-o', 'UUID,FSTYPE,TARGET', '/var/lib/labweaver/data').split()
    if mount != [data_node['dataDiskUuid'], 'ext4', '/var/lib/labweaver/data']:
        raise ValueError(data_node['name'] + ' data disk is not mounted by UUID at /var/lib/labweaver/data: ' + ' '.join(mount))
    rawfile_root = ssh(data_node, 'findmnt', '-n', '-o', 'SOURCE,TARGET', '/var/lib/labweaver/rawfile').split()
    if len(rawfile_root) != 2 or not rawfile_root[0].endswith('[/rawfile]'):
        raise ValueError(data_node['name'] + ' Rawfile pool is not bind-mounted from the data disk')
    evidence['dataDisk'] = {'mount': mount, 'rawfileBind': rawfile_root}
    rawfile_sc = get('storageclass', 'lw-rawfile')
    if not rawfile_sc or rawfile_sc['provisioner'] != 'rawfile.csi.openebs.io' or rawfile_sc['volumeBindingMode'] != 'WaitForFirstConsumer' or rawfile_sc['parameters'] != {'csi.storage.k8s.io/fstype': 'ext4', 'thinProvision': 'true', 'formatOptions': '-m 0'}:
        raise ValueError('lw-rawfile StorageClass differs from the plan')
    nfs_sc = get('storageclass', 'lw-nfs-data')
    if not nfs_sc or nfs_sc['provisioner'] != 'nfs.csi.k8s.io' or nfs_sc['parameters'] != {'server': data_node['address'], 'share': '/var/lib/labweaver/data/nfs', 'mountPermissions': '0777'}:
        raise ValueError('lw-nfs-data StorageClass differs from the plan')
    plugins = json.loads(kubectl('-n', 'openebs', 'get', 'pods', '-l', 'app.kubernetes.io/name=rawfile-localpv,component=node', '-o', 'json'))['items']
    running = sorted(p['spec']['nodeName'] for p in plugins if p['status'].get('phase') == 'Running' and all(c.get('ready') for c in p['status'].get('containerStatuses', [])))
    if running != sorted(workers):
        raise ValueError('Rawfile node plugin is not Running/Ready on every worker: ' + ', '.join(running))
    evidence['rawfileNodePods'] = {p['spec']['nodeName']: p['metadata']['uid'] for p in plugins}
    for namespace, deployment in (('kueue-system', 'kueue-controller-manager'), ('lw-registry', 'docker-mirror')):
        kubectl('-n', namespace, 'wait', 'deployment/' + deployment, '--for=condition=Available', '--timeout=5m')
        evidence[deployment] = get('deployment', deployment, namespace)['metadata']['uid']
    plugin = get('daemonset', 'nvidia-device-plugin', 'kube-system')
    if not plugin or plugin['status'].get('numberReady', 0) < len(gpu_nodes) or plugin['status']['numberReady'] != plugin['status']['desiredNumberScheduled']:
        raise ValueError('nvidia-device-plugin DaemonSet is not Ready')
    evidence['gpu'] = {'daemonSetUid': plugin['metadata']['uid'], 'nodes': {}}
    for name in sorted(gpu_nodes):
        gpu = nodes[name]
        mode = gpu['metadata']['labels'].get('nvidia.com/device-plugin.config', '')
        allocatable = gpu['status']['allocatable']
        if mode == 'exclusive':
            if allocatable.get('nvidia.com/gpu') != '1':
                raise ValueError(name + ' exclusive mode must expose nvidia.com/gpu: 1')
        elif not mode.startswith('time-slice-') or allocatable.get('nvidia.com/gpu.shared') != mode.removeprefix('time-slice-'):
            raise ValueError(name + ' time-slice mode does not expose the configured nvidia.com/gpu.shared replicas')
        evidence['gpu']['nodes'][name] = {'config': mode, 'allocatable': {k: v for k, v in allocatable.items() if k.startswith('nvidia.com/')}}
    # Real pull-through: the mirror fetches a manifest through the egress proxy.
    port = {'dev': 19500, 'test': 19501, 'prod': 19502}[stage]
    forward = subprocess.Popen(['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], '-n', 'lw-registry', 'port-forward', '--address=127.0.0.1', 'deployment/docker-mirror', str(port) + ':5000'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        wait_forwarded_port(forward, port)
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        request = urllib.request.Request('http://127.0.0.1:' + str(port) + '/v2/library/busybox/manifests/1.37', headers={'Accept': 'application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json'})
        until = time.monotonic() + 90
        while True:
            try:
                with opener.open(request, timeout=60) as response:
                    evidence['dockerMirrorPull'] = {'status': response.status, 'digest': response.headers.get('Docker-Content-Digest')}
                break
            except (urllib.error.URLError, ConnectionError, TimeoutError):
                if time.monotonic() >= until:
                    raise ValueError('docker-mirror could not serve an upstream manifest')
                time.sleep(3)
    finally:
        forward.terminate()
        forward.wait(timeout=10)
    if mutate:
        evidence['probes'] = platform_probes(kubectl, get, apply, ns, image, sorted(workers))
    save_evidence(private, 'platform-' + stage + '.json', evidence)
    return evidence


def platform_probes(kubectl, get, apply, ns, image, workers):
    """Mutating dev/test probes: storage classes and the user-runtime handler/profiles on both workers."""
    def delete(kind, name, plural, group='api/v1'):
        obj = get(kind, name, ns)
        if obj:
            body = {'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': obj['metadata']['uid']}}
            kubectl('delete', '--raw=/' + group + '/namespaces/' + ns + '/' + plural + '/' + name, '-f', '-', data=json.dumps(body).encode())
            kubectl('-n', ns, 'wait', kind + '/' + name, '--for=delete', '--timeout=3m')
    restricted = {'allowPrivilegeEscalation': False, 'capabilities': {'drop': ['ALL']}}
    limits = {'requests': {'cpu': '20m', 'memory': '32Mi'}, 'limits': {'cpu': '200m', 'memory': '128Mi'}}
    result = {}
    suffix = uuid.uuid4().hex[:10]
    claims = {'nfs': 'bootstrap-nfs-' + suffix, 'rawfile': 'bootstrap-rawfile-' + suffix}
    pod = 'bootstrap-storage-' + suffix
    try:
        for kind, name in claims.items():
            apply({'apiVersion': 'v1', 'kind': 'PersistentVolumeClaim', 'metadata': {'name': name, 'namespace': ns}, 'spec': {'accessModes': ['ReadWriteOnce'], 'storageClassName': 'lw-nfs-data' if kind == 'nfs' else 'lw-rawfile', 'resources': {'requests': {'storage': '1Gi'}}}})
        apply({'apiVersion': 'v1', 'kind': 'Pod', 'metadata': {'name': pod, 'namespace': ns}, 'spec': {'automountServiceAccountToken': False, 'restartPolicy': 'Never', 'activeDeadlineSeconds': 300, 'nodeSelector': {'labweaver.io/user-runtime': 'true'},
            'containers': [{'name': 'probe', 'image': image, 'command': ['sh', '-c', 'for d in nfs rawfile; do echo "$d-ok" > /mnt/$d/probe && cat /mnt/$d/probe; done; df -k /mnt/rawfile | tail -1'], 'securityContext': restricted, 'resources': limits,
                            'volumeMounts': [{'name': 'nfs', 'mountPath': '/mnt/nfs'}, {'name': 'rawfile', 'mountPath': '/mnt/rawfile'}]}],
            'volumes': [{'name': kind, 'persistentVolumeClaim': {'claimName': name}} for kind, name in claims.items()]}})
        kubectl('-n', ns, 'wait', 'pod/' + pod, '--for=jsonpath={.status.phase}=Succeeded', '--timeout=5m')
        output = kubectl('-n', ns, 'logs', pod).decode().split()
        if output[:2] != ['nfs-ok', 'rawfile-ok']:
            raise ValueError('storage probe could not write/read both volumes')
        result['storage'] = {'node': get('pod', pod, ns)['spec']['nodeName'], 'claims': {k: get('persistentvolumeclaim', n, ns)['spec']['volumeName'] for k, n in claims.items()}, 'rawfileDfKiB': output[2:]}
    finally:
        delete('pod', pod, 'pods')
        for name in claims.values():
            delete('persistentvolumeclaim', name, 'persistentvolumeclaims')
    result['userRuntime'] = {}
    for node in workers:
        name = 'bootstrap-userns-' + uuid.uuid4().hex[:10]
        try:
            apply({'apiVersion': 'v1', 'kind': 'Pod', 'metadata': {'name': name, 'namespace': ns}, 'spec': {
                'runtimeClassName': 'labweaver-user', 'hostUsers': False, 'automountServiceAccountToken': False, 'restartPolicy': 'Never', 'activeDeadlineSeconds': 180,
                'nodeSelector': {'kubernetes.io/hostname': node},
                # Nested unshare runs as uid 1000 like the sandbox user and rootless dockerd:
                # mapping the parent's uid 0 needs CAP_SETFCAP (Linux >= 5.12), which is dropped.
                'securityContext': {'runAsUser': 1000, 'runAsGroup': 1000, 'runAsNonRoot': True, 'seccompProfile': {'type': 'Localhost', 'localhostProfile': 'labweaver/user-nested.json'}, 'appArmorProfile': {'type': 'Localhost', 'localhostProfile': 'labweaver-user-nested'}},
                'containers': [{'name': 'probe', 'image': image, 'command': ['sh', '-c', 'cat /proc/self/uid_map; cat /proc/self/attr/current; unshare -U -r id -u'], 'securityContext': restricted, 'resources': limits}]}})
            kubectl('-n', ns, 'wait', 'pod/' + name, '--for=jsonpath={.status.phase}=Succeeded', '--timeout=3m')
            lines = kubectl('-n', ns, 'logs', name).decode().splitlines()
            host_start = int(lines[0].split()[1])
            if host_start < 65536 or not lines[1].startswith('labweaver-user-nested') or lines[2].strip() != '0':
                raise ValueError('user-runtime probe on ' + node + ' is not in a user namespace with the nested profiles: ' + ' | '.join(lines))
            result['userRuntime'][node] = {'uidMap': lines[0].split(), 'appArmor': lines[1].strip(), 'nestedUnshare': True}
        finally:
            delete('pod', name, 'pods')
    return result


def verify_node_authority(desired, live):
    """Compare the effective authorization, not just its bootstrap annotation."""
    name = desired['metadata']['name']
    kind = desired['kind']
    if not live or live.get('kind') != kind or live['metadata']['name'] != name or live['metadata'].get('deletionTimestamp'):
        raise ValueError('missing or deleting node authority: ' + name)
    if kind == 'ClusterRoleBinding':
        if any(live.get(key) != desired[key] for key in ('roleRef', 'subjects')):
            raise ValueError('unexpected node authority binding: ' + name)
    elif kind == 'ClusterRole':
        if live.get('rules') != desired['rules'] or 'aggregationRule' in live:
            raise ValueError('unexpected node permissions: ' + name)
    else:
        digest = hashlib.sha256(json.dumps(desired, sort_keys=True).encode()).hexdigest()
        if live['metadata'].get('annotations', {}).get('labweaver.io/desired-sha256') != digest:
            raise ValueError('unexpected node admission policy digest: ' + name)
        spec = copy.deepcopy(desired['spec'])
        if kind == 'ValidatingAdmissionPolicy':
            # Kubernetes 1.35 defaults MatchResources only if present.
            match = spec['matchConstraints']
            match.setdefault('matchPolicy', 'Equivalent')
            match.setdefault('namespaceSelector', {})
            match.setdefault('objectSelector', {})
            for rule in match['resourceRules']:
                rule.setdefault('scope', '*')
        if live.get('spec') != spec:
            raise ValueError('unexpected node admission policy spec: ' + name)


def verify_node_fences(kubectl, get, worker, namespace):
    """Prove both Deny bindings are active before granting node authority.

    The bootstrap caller does not need to impersonate an already privileged
    worker. Only these marked server dry-runs also match the worker policies.
    """
    name = 'bootstrap-eviction-' + uuid.uuid4().hex
    eviction = {'apiVersion': 'policy/v1', 'kind': 'Eviction',
                'metadata': {'name': name, 'namespace': namespace}, 'deleteOptions': {'dryRun': ['All']}}
    probes = (
        ('lw-node-admin-labels', ['patch', 'node', worker, '--dry-run=server', '--type=merge', '-p',
                                  json.dumps({'metadata': {'annotations': {'labweaver.io/node-fence-probe': name}}})],
         None, b'Only the designated stage worker'),
        ('lw-node-admin-evictions', ['create', '--raw=/api/v1/namespaces/' + namespace + '/pods/' + name + '/eviction?dryRun=All', '-f', '-'],
         json.dumps(eviction).encode(), b'Eviction is restricted'),
    )
    for policy, command, data, reason in probes:
        live = get('validatingadmissionpolicy', policy)
        if not live:
            raise ValueError('node admission policy missing: ' + policy)
        kubectl('wait', 'validatingadmissionpolicy/' + policy,
                '--for=jsonpath={.status.observedGeneration}=' + str(live['metadata']['generation']), '--timeout=30s')
        status = get('validatingadmissionpolicy', policy)['status']
        if 'typeChecking' not in status or status['typeChecking'].get('expressionWarnings'):
            raise ValueError('node policy failed type checking: ' + policy)
        result = subprocess.run(['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], *command], input=data, capture_output=True)
        if not result.returncode or policy.encode() not in result.stderr or reason not in result.stderr:
            raise ValueError('node admission denial not proven: ' + policy)


def verify(kubectl, get, apply, wait, private, stage, image, site, stage_only=False, node_admin_stage='dev'):
    def delete_observed(kind, name, namespace, uid):
        uri = '/api/v1/namespaces/' + namespace + '/pods/' + name if kind == 'Pod' else '/api/v1/namespaces/' + name
        body = {'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': uid}}
        kubectl('delete', '--raw=' + uri, '-f', '-', data=json.dumps(body).encode())
    ns = 'lw-' + stage
    evidence = {'stage': stage, 'pods': [], 'admission': {}}
    portal = site.portal(stage)
    addresses = sorted({entry[4][0] for entry in socket.getaddrinfo(portal, 443, type=socket.SOCK_STREAM)})
    if site.public_address not in addresses:
        raise ValueError('portal DNS does not target the retained public entry')
    expected_dns = {portal}
    wait('certificate', 'access-gateway-public', ns)
    certificate = get('certificate', 'access-gateway-public', ns)
    if set(certificate['spec']['dnsNames']) != expected_dns:
        raise ValueError('stage public certificate SANs differ from the portal hostname')
    evidence['publicTls'] = {'dnsAddresses': addresses, 'dnsNames': sorted(expected_dns), 'certificateUid': certificate['metadata']['uid'], 'certificateReady': True, 'gatewayUid': get('gateway', 'labweaver-public', 'lw-ingress')['metadata']['uid'], 'portalHandshake': 'pending_business_apply', 'decision': 'Main approved no temporary Gateway TLS termination before access-gateway deployment'}
    cluster = get('cluster.postgresql.cnpg.io', 'business-db', ns)
    wait('cluster.postgresql.cnpg.io', 'business-db', ns)
    if cluster['spec']['instances'] != 1:
        raise ValueError('dev/test database must have exactly one instance')
    primary = cluster['status']['currentPrimary']
    role = kubectl('-n', ns, 'exec', primary, '--', 'psql', '--no-psqlrc', '-d', 'labweaver', '-tAc', "SELECT rolcreatedb AND NOT rolsuper AND NOT rolcreaterole AND NOT rolreplication AND NOT rolbypassrls FROM pg_roles WHERE rolname='lw_test';").decode().strip()
    if role != 't':
        raise ValueError('test database role permissions are incorrect')
    evidence['database'] = {'clusterUid': cluster['metadata']['uid'], 'primary': primary, 'testRoleCreatedbOnly': True}
    vfio = site.vfio_node
    if vfio is None:
        evidence['v100'] = {'present': False}
    else:
        driver = ssh(vfio, 'readlink', '-f', '/sys/bus/pci/devices/' + vfio['vfio']['pciAddress'] + '/driver').strip()
        if Path(driver).name != 'vfio-pci':
            raise ValueError('authorized V100 is not bound to vfio-pci')
        virt = json.loads(kubectl('get', 'kubevirt', '-A', '-o', 'json'))['items'][0]
        mapping = virt['spec']['configuration']['permittedHostDevices']['pciHostDevices']
        if not any(d['resourceName'] == 'nvidia.com/Tesla_V100' and d['pciVendorSelector'].lower() == '10de:1db5' for d in mapping):
            raise ValueError('KubeVirt V100 mapping is missing')
        evidence['v100'] = {'present': True, 'node': vfio['name'], 'driver': driver, 'kubevirtUid': virt['metadata']['uid'], 'permittedHostDevices': mapping}

    def delete_pod(name):
        obj = get('pod', name, ns)
        if obj:
            delete_observed('Pod', name, ns, obj['metadata']['uid'])
            kubectl('-n', ns, 'wait', 'pod/' + name, '--for=delete', '--timeout=2m')

    # Exercise actual runtime and cross-worker Pod connectivity, not just config rendering.
    probes = []
    try:
        if len(site.workers) < 2:
            raise ValueError('cross-worker connectivity acceptance requires at least two site workers')
        for worker in [node['name'] for node in site.workers][:2]:
            name = 'bootstrap-runsc-' + uuid.uuid4().hex[:12]
            probes.append(name)
            apply({'apiVersion': 'v1', 'kind': 'Pod', 'metadata': {'name': name, 'namespace': ns}, 'spec': {'runtimeClassName': 'labweaver-task', 'nodeSelector': {'kubernetes.io/hostname': worker}, 'automountServiceAccountToken': False, 'restartPolicy': 'Never', 'activeDeadlineSeconds': 300, 'containers': [{'name': 'probe', 'image': image, 'command': ['sh', '-c', 'mkdir -p /tmp/www; echo connected >/tmp/www/index.html; httpd -f -p 8080 -h /tmp/www'], 'securityContext': {'allowPrivilegeEscalation': False, 'capabilities': {'drop': ['ALL']}}, 'resources': {'requests': {'cpu': '20m', 'memory': '32Mi'}, 'limits': {'cpu': '200m', 'memory': '128Mi'}}}]}})
            wait('pod', name, ns, timeout='3m')
            pod = get('pod', name, ns)
            dmesg = kubectl('-n', ns, 'exec', name, '--', 'dmesg').decode()
            if 'gVisor' not in dmesg:
                raise ValueError('runtime probe did not identify gVisor')
            evidence['pods'].append({'name': name, 'uid': pod['metadata']['uid'], 'node': pod['spec']['nodeName'], 'ip': pod['status']['podIP'], 'gvisor': True})
        for index in (0, 1):
            peer = evidence['pods'][1 - index]['ip']
            result = kubectl('-n', ns, 'exec', probes[index], '--', 'wget', '-qO-', '-T', '10', 'http://' + peer + ':8080').decode().strip()
            if result != 'connected':
                raise ValueError('cross-worker pod connectivity failed')
        evidence['crossWorkerConnectivity'] = True
    finally:
        for name in probes:
            delete_pod(name)

    # Real impersonated requests, including DELETE oldObject and RBAC subject constraints.
    actor = 'system:serviceaccount:' + ns + ':resource-worker'
    project = uuid.uuid4()
    own = ns + '-p-' + project.hex
    foreign = 'lw-test-p-' + project.hex if stage != 'test' else 'lw-dev-p-' + project.hex
    def project_ns(name, label, privileged=False):
        labels = {'labweaver.io/stage': label, 'labweaver.io/project-id': str(project), 'pod-security.kubernetes.io/enforce': 'privileged' if privileged else 'baseline', 'pod-security.kubernetes.io/warn': 'baseline', 'pod-security.kubernetes.io/audit': 'baseline'}
        if privileged:
            labels['labweaver.io/privileged-containers'] = 'true'
        return {'apiVersion': 'v1', 'kind': 'Namespace', 'metadata': {'name': name, 'labels': labels}}
    def impersonate(verb, obj, denied=False, identity=None):
        cmd = ['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], '--as=' + (identity or actor), verb, '-f', '-']
        body = obj
        if verb == 'delete':
            name = obj['metadata']['name']
            uid = get('namespace', name)['metadata']['uid']
            cmd += ['--raw=/api/v1/namespaces/' + name]
            body = {'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': uid}}
            if stage_only and denied:
                body['dryRun'] = ['All']
        else:
            cmd += ['-o', 'json']
            if stage_only and denied:
                cmd += ['--dry-run=server']
        result = subprocess.run(cmd, input=json.dumps(body).encode(), capture_output=True)
        if denied:
            if result.returncode == 0 or not any(reason in result.stderr.lower() for reason in (b'forbidden', b'denied request')):
                raise ValueError('expected stage admission denial was not returned: ' + result.stderr.decode())
            return {'denied': True, 'reason': result.stderr.decode()}
        if result.returncode:
            raise ValueError('own-stage worker operation failed: ' + result.stderr.decode())
        return json.loads(result.stdout)
    other_stage = 'test' if stage != 'test' else 'dev'
    # The own namespace is the privileged-containers form worker-boundary allows: PodSecurity
    # enforces nothing there, so the project-pods VAP alone must reject the unsafe Pods below.
    own_obj = project_ns(own, stage, privileged=True)
    foreign_obj = project_ns(foreign, other_stage)
    try:
        evidence['admission']['foreignCreate'] = impersonate('create', foreign_obj, True)
        created = impersonate('create', own_obj)
        evidence['admission']['ownNamespaceUid'] = created['metadata']['uid']
        if stage_only:
            foreign_delete = get('namespace', 'lw-' + other_stage)
            if foreign_delete is None:
                raise ValueError('real opposite-stage namespace is required for the denial probe')
        else:
            apply(foreign_obj)
            foreign_delete = get('namespace', foreign)
        foreign_uid = foreign_delete['metadata']['uid']
        evidence['admission']['foreignDelete'] = impersonate('delete', foreign_delete, True)
        if get('namespace', foreign_delete['metadata']['name'])['metadata']['uid'] != foreign_uid:
            raise ValueError('foreign namespace changed during denied deletion')
        binding = {'apiVersion': 'rbac.authorization.k8s.io/v1', 'kind': 'RoleBinding', 'metadata': {'name': ns + '-worker', 'namespace': own, 'labels': {'labweaver.io/stage': stage}}, 'roleRef': {'apiGroup': 'rbac.authorization.k8s.io', 'kind': 'ClusterRole', 'name': 'lw-resource-project'}, 'subjects': [{'kind': 'ServiceAccount', 'namespace': ns, 'name': 'resource-worker'}]}
        # Admission runs before the eviction handler looks up the Pod. A random
        # nonexistent target must reach NotFound only after project authorization.
        node_operations = get('validatingadmissionpolicy', 'lw-node-admin-evictions') is not None
        probe_name = 'bootstrap-eviction-' + uuid.uuid4().hex
        preconditions = {'uid': str(uuid.uuid4()), 'resourceVersion': '1'}
        def eviction_probe(namespace, expected, identity=actor, conditions=preconditions):
            body = {'apiVersion': 'policy/v1', 'kind': 'Eviction',
                    'metadata': {'name': probe_name, 'namespace': namespace},
                    'deleteOptions': {'dryRun': ['All'], 'preconditions': conditions}}
            path = f'/api/v1/namespaces/{namespace}/pods/{probe_name}/eviction?dryRun=All'
            result = subprocess.run(['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], '--as=' + identity,
                                     'create', '--raw=' + path, '-f', '-'], input=json.dumps(body).encode(), capture_output=True)
            if result.returncode == 0 or expected not in result.stderr:
                raise ValueError('unexpected eviction admission response: ' + result.stderr.decode())
        runner = 'system:serviceaccount:' + ns + ':test-runner'
        eviction_probe(own, b'Forbidden', identity=runner)
        if node_operations and stage == node_admin_stage == 'prod':
            eviction_probe(own, b'Existing delete permission')
        else:
            eviction_probe(own, b'Forbidden')
        created_binding = impersonate('create', binding)
        evidence['admission']['ownBindingUid'] = created_binding['metadata']['uid']
        if node_operations and stage == node_admin_stage == 'prod':
            eviction_probe(own, b'NotFound')
            for key in preconditions:
                eviction_probe(own, b'lw-node-admin-evictions', conditions={key: preconditions[key]})
            for target in (ns, foreign_delete['metadata']['name'], 'kube-system'):
                eviction_probe(target, b'lw-node-admin-evictions')
            evidence['admission']['eviction'] = 'project-only, delete authorized, UID and RV required; dry-run'
        else:
            eviction_probe(own, b'Forbidden')
            evidence['admission']['eviction'] = 'forbidden'
        created_binding['subjects'][0]['namespace'] = 'lw-' + other_stage
        evidence['admission']['crossStageBinding'] = impersonate('replace', created_binding, True)
        # project-pods VAP: real worker identity, server-side dry-run only.
        def pod_dry_run(spec, denied):
            body = {'apiVersion': 'v1', 'kind': 'Pod', 'metadata': {'name': 'bootstrap-admission-' + uuid.uuid4().hex[:8], 'namespace': own}, 'spec': spec}
            result = subprocess.run(['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], '--as=' + actor, 'create', '--dry-run=server', '-f', '-', '-o', 'json'], input=json.dumps(body).encode(), capture_output=True)
            if denied:
                if result.returncode == 0 or ('lw-' + stage + '-project-pods').encode() not in result.stderr:
                    raise ValueError('project-pods policy did not deny: ' + result.stderr.decode())
                return {'denied': True, 'reason': result.stderr.decode().strip()}
            if result.returncode:
                raise ValueError('project-pods policy denied a compliant Pod: ' + result.stderr.decode())
            return {'admitted': True}
        container = {'name': 'probe', 'image': image, 'command': ['true'], 'securityContext': {'allowPrivilegeEscalation': False, 'capabilities': {'drop': ['ALL']}}}
        compliant = {'runtimeClassName': 'labweaver-user', 'hostUsers': False, 'securityContext': {'seccompProfile': {'type': 'RuntimeDefault'}}, 'containers': [container]}
        evidence['admission']['projectPodCompliant'] = pod_dry_run(compliant, False)
        evidence['admission']['projectPodHostPath'] = pod_dry_run({**compliant, 'volumes': [{'name': 'host', 'hostPath': {'path': '/'}}], 'containers': [{**container, 'volumeMounts': [{'name': 'host', 'mountPath': '/host'}]}]}, True)
        evidence['admission']['projectPodHostUsers'] = pod_dry_run({**compliant, 'hostUsers': True}, True)
        worker = next(node['name'] for node in site.workers if not site.is_local(node))
        current = get('node', worker)
        scheduling = {'unschedulable': not current['spec'].get('unschedulable', False)}
        def node_patch(body, denial=None, node=worker, identity=actor):
            result = subprocess.run(['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], '--as=' + identity,
                                     'patch', 'node', node, '--type=merge', '-p', json.dumps(body),
                                     '--dry-run=server'], capture_output=True)
            if (denial is None and result.returncode) or (denial and (not result.returncode or denial not in result.stderr)):
                raise ValueError('unexpected node admission response: ' + result.stderr.decode())
        node_patch({'spec': scheduling}, b'Forbidden', identity=runner)
        if node_operations:
            node_patch({'spec': scheduling}, b'Forbidden', node=site.role('control-plane')[0]['name'])
        group = current['metadata']['labels']['labweaver.io/node-group']
        label = {'metadata': {'labels': {'labweaver.io/node-group': 'probe' if group != 'probe' else 'probe-alt'}}}
        if stage == node_admin_stage:
            node_patch(label)
            node_patch({'spec': scheduling}, None if node_operations else b'lw-node-admin-labels')
            for forbidden in (
                {'metadata': {'labels': {'labweaver.io/foreign': uuid.uuid4().hex}}},
                {**label, 'spec': scheduling},
                {'spec': {**scheduling, 'taints': [{'key': 'bootstrap-probe', 'effect': 'NoSchedule'}]}},
                {'metadata': {'annotations': {'labweaver.io/probe': 'true'}}, 'spec': scheduling},
            ):
                node_patch(forbidden, b'lw-node-admin-labels')
            evidence['admission']['nodeAdmin'] = {'nodeGroupAdmitted': True, 'schedulingAdmitted': node_operations}
        else:
            node_patch(label, b'Forbidden')
            node_patch({'spec': scheduling}, b'Forbidden')
            evidence['admission']['nodeAdmin'] = 'forbidden'
        if stage_only:
            opposite_ns = 'lw-' + other_stage
            opposite_sa = get('serviceaccount', 'resource-worker', opposite_ns)
            if opposite_sa is None:
                raise ValueError('real opposite-stage worker ServiceAccount is required')
            reverse_actor = 'system:serviceaccount:' + opposite_ns + ':resource-worker'
            evidence['admission']['reverseActorServiceAccountUid'] = opposite_sa['metadata']['uid']
            evidence['admission']['reverseCreate'] = impersonate('create', own_obj, True, reverse_actor)
            evidence['admission']['reverseDelete'] = impersonate('delete', get('namespace', ns), True, reverse_actor)
            reverse_binding = {'apiVersion': 'rbac.authorization.k8s.io/v1', 'kind': 'RoleBinding', 'metadata': {'name': opposite_ns + '-worker', 'namespace': own, 'labels': {'labweaver.io/stage': other_stage}}, 'roleRef': binding['roleRef'], 'subjects': [{'kind': 'ServiceAccount', 'namespace': opposite_ns, 'name': 'resource-worker'}]}
            evidence['admission']['reverseBinding'] = impersonate('create', reverse_binding, True, reverse_actor)
            evidence['admission']['crossStageProbesDryRun'] = True
        impersonate('delete', own_obj)
        kubectl('wait', 'namespace/' + own, '--for=delete', '--timeout=2m')
    finally:
        for name in ((own,) if stage_only else (own, foreign)):
            obj = get('namespace', name)
            if obj:
                delete_observed('Namespace', name, None, obj['metadata']['uid'])
                kubectl('wait', 'namespace/' + name, '--for=delete', '--timeout=2m')

    # Metrics must have real cAdvisor samples.
    metric_port = {'dev': 19090, 'test': 19091, 'prod': 19092}[stage]
    forward = subprocess.Popen(['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], '-n', 'lw-monitoring', 'port-forward', '--address=127.0.0.1', 'service/monitoring-kube-prometheus-prometheus', str(metric_port) + ':9090'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        wait_forwarded_port(forward, metric_port)
        until = time.monotonic() + 120
        while True:
            try:
                url = 'http://127.0.0.1:' + str(metric_port) + '/api/v1/query?' + urllib.parse.urlencode({'query': 'container_cpu_usage_seconds_total'})
                with urllib.request.urlopen(url, timeout=10) as response:
                    data = json.load(response)
                if data['status'] == 'success' and data['data']['result']:
                    evidence['cadvisorSeries'] = len(data['data']['result'])
                    break
            except (urllib.error.URLError, TimeoutError):
                pass
            if time.monotonic() >= until:
                raise ValueError('Prometheus returned no cAdvisor CPU series')
            time.sleep(3)
    finally:
        forward.terminate()
        forward.wait(timeout=10)
    evidence['runtimeClass'] = get('runtimeclass', 'labweaver-task')
    if vfio is not None:
        v100 = get('node', vfio['name'])['status']['allocatable'].get('nvidia.com/Tesla_V100')
        if not v100 or int(v100) < 1:
            raise ValueError('V100 hostDevice is not allocatable')
        evidence['v100Allocatable'] = v100
    path = private / ('acceptance-' + stage + '.json')
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, 'w') as stream:
        json.dump(evidence, stream, indent=2)
    return evidence
