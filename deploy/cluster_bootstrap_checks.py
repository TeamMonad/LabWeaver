#!/usr/bin/env python3
"""Acceptance checks for the real bootstrap; no application images or credentials printed."""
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


def verify(kubectl, get, apply, wait, private, stage, image):
    from kubernetes import client, config
    config.load_kube_config(os.environ['KUBECONFIG'])
    configuration = client.Configuration.get_default_copy()
    configuration.no_proxy = os.environ.get('NO_PROXY', '')
    api = client.CoreV1Api(client.ApiClient(configuration))
    ns = 'lw-' + stage
    evidence = {'stage': stage, 'pods': [], 'admission': {}}
    portal = ('dev' if stage == 'dev' else 'test') + '.labweaver.2018wzh.top'
    addresses = sorted({entry[4][0] for entry in socket.getaddrinfo(portal, 443, type=socket.SOCK_STREAM)})
    if '49.52.27.63' not in addresses:
        raise ValueError('portal DNS does not target the retained public entry')
    runtime_base = stage + '.runtime.labweaver.2018wzh.top'
    expected_dns = {portal, runtime_base, '*.' + runtime_base}
    wait('certificate', 'access-gateway-public', ns)
    certificate = get('certificate', 'access-gateway-public', ns)
    if set(certificate['spec']['dnsNames']) != expected_dns:
        raise ValueError('stage public certificate SANs differ from portal/runtime hosts')
    for hostname in (runtime_base, 'bootstrap-probe.' + runtime_base):
        if '49.52.27.63' not in {entry[4][0] for entry in socket.getaddrinfo(hostname, 443, type=socket.SOCK_STREAM)}:
            raise ValueError('runtime DNS does not target the public entry')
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
    driver = subprocess.check_output(['ssh', '-o', 'BatchMode=yes', 'dase@49.52.27.97', 'readlink', '-f', '/sys/bus/pci/devices/0000:af:00.0/driver'], text=True).strip()
    if Path(driver).name != 'vfio-pci':
        raise ValueError('authorized V100 is not bound to vfio-pci')
    virt = json.loads(kubectl('get', 'kubevirt', '-A', '-o', 'json'))['items'][0]
    mapping = virt['spec']['configuration']['permittedHostDevices']['pciHostDevices']
    if not any(d['resourceName'] == 'nvidia.com/Tesla_V100' and d['pciVendorSelector'].lower() == '10de:1db5' for d in mapping):
        raise ValueError('KubeVirt V100 mapping is missing')
    evidence['v100'] = {'driver': driver, 'kubevirtUid': virt['metadata']['uid'], 'permittedHostDevices': mapping}

    def delete_pod(name):
        obj = get('pod', name, ns)
        if obj:
            api.delete_namespaced_pod(name, ns, body=client.V1DeleteOptions(preconditions=client.V1Preconditions(uid=obj['metadata']['uid'])))
            kubectl('-n', ns, 'wait', 'pod/' + name, '--for=delete', '--timeout=2m')

    # Exercise actual runtime and cross-worker Pod connectivity, not just config rendering.
    probes = []
    try:
        for worker in ('v1-worker-97', 'v1-worker-158'):
            name = 'bootstrap-runsc-' + uuid.uuid4().hex[:12]
            probes.append(name)
            apply({'apiVersion': 'v1', 'kind': 'Pod', 'metadata': {'name': name, 'namespace': ns}, 'spec': {'runtimeClassName': 'labweaver-sandbox', 'nodeSelector': {'kubernetes.io/hostname': worker}, 'automountServiceAccountToken': False, 'restartPolicy': 'Never', 'activeDeadlineSeconds': 300, 'containers': [{'name': 'probe', 'image': image, 'command': ['sh', '-c', 'mkdir -p /tmp/www; echo connected >/tmp/www/index.html; httpd -f -p 8080 -h /tmp/www'], 'securityContext': {'allowPrivilegeEscalation': False, 'capabilities': {'drop': ['ALL']}}, 'resources': {'requests': {'cpu': '20m', 'memory': '32Mi'}, 'limits': {'cpu': '200m', 'memory': '128Mi'}}}]}})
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
    def project_ns(name, label):
        return {'apiVersion': 'v1', 'kind': 'Namespace', 'metadata': {'name': name, 'labels': {'labweaver.io/stage': label, 'labweaver.io/project-id': str(project), 'pod-security.kubernetes.io/enforce': 'baseline'}}}
    def impersonate(verb, obj, denied=False):
        cmd = ['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], '--as=' + actor, verb, '-f', '-']
        body = obj
        if verb == 'delete':
            name = obj['metadata']['name']
            uid = get('namespace', name)['metadata']['uid']
            cmd += ['--raw=/api/v1/namespaces/' + name]
            body = {'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': uid}}
        else:
            cmd += ['-o', 'json']
        result = subprocess.run(cmd, input=json.dumps(body).encode(), capture_output=True)
        if denied:
            if result.returncode == 0 or not any(reason in result.stderr.lower() for reason in (b'forbidden', b'denied request')):
                raise ValueError('expected stage admission denial was not returned: ' + result.stderr.decode())
            return {'denied': True, 'reason': result.stderr.decode()}
        if result.returncode:
            raise ValueError('own-stage worker operation failed: ' + result.stderr.decode())
        return json.loads(result.stdout)
    other_stage = 'test' if stage != 'test' else 'dev'
    own_obj = project_ns(own, stage)
    foreign_obj = project_ns(foreign, other_stage)
    try:
        evidence['admission']['foreignCreate'] = impersonate('create', foreign_obj, True)
        created = impersonate('create', own_obj)
        evidence['admission']['ownNamespaceUid'] = created['metadata']['uid']
        apply(foreign_obj)
        foreign_uid = get('namespace', foreign)['metadata']['uid']
        evidence['admission']['foreignDelete'] = impersonate('delete', foreign_obj, True)
        if get('namespace', foreign)['metadata']['uid'] != foreign_uid:
            raise ValueError('foreign namespace changed during denied deletion')
        binding = {'apiVersion': 'rbac.authorization.k8s.io/v1', 'kind': 'RoleBinding', 'metadata': {'name': ns + '-worker', 'namespace': own, 'labels': {'labweaver.io/stage': stage}}, 'roleRef': {'apiGroup': 'rbac.authorization.k8s.io', 'kind': 'ClusterRole', 'name': 'lw-resource-project'}, 'subjects': [{'kind': 'ServiceAccount', 'namespace': ns, 'name': 'resource-worker'}]}
        created_binding = impersonate('create', binding)
        evidence['admission']['ownBindingUid'] = created_binding['metadata']['uid']
        created_binding['subjects'][0]['namespace'] = 'lw-' + other_stage
        evidence['admission']['crossStageBinding'] = impersonate('replace', created_binding, True)
        impersonate('delete', own_obj)
        kubectl('wait', 'namespace/' + own, '--for=delete', '--timeout=2m')
    finally:
        for name in (own, foreign):
            obj = get('namespace', name)
            if obj:
                api.delete_namespace(name, body=client.V1DeleteOptions(preconditions=client.V1Preconditions(uid=obj['metadata']['uid'])))
                kubectl('wait', 'namespace/' + name, '--for=delete', '--timeout=2m')

    # Metrics must have real cAdvisor samples.
    forward = subprocess.Popen(['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], '-n', 'lw-monitoring', 'port-forward', '--address=127.0.0.1', 'service/monitoring-kube-prometheus-prometheus', '19090:9090'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        until = time.monotonic() + 120
        while True:
            try:
                url = 'http://127.0.0.1:19090/api/v1/query?' + urllib.parse.urlencode({'query': 'container_cpu_usage_seconds_total'})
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
    evidence['runtimeClass'] = get('runtimeclass', 'labweaver-sandbox')
    v100 = get('node', 'v1-worker-97')['status']['allocatable'].get('nvidia.com/Tesla_V100')
    if not v100 or int(v100) < 1:
        raise ValueError('V100 hostDevice is not allocatable')
    evidence['v100Allocatable'] = v100
    path = private / ('acceptance-' + stage + '.json')
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, 'w') as stream:
        json.dump(evidence, stream, indent=2)
    return evidence
