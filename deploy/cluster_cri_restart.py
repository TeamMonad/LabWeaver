"""UID-fenced, serial CRI environment activation with a two-minute health gate."""
import json
import time

from cluster_site import Site


def restart_cri(kubectl, get, run, private, receipt, node, registry):
    address = node['address']
    service = Site.cri_service(node)
    local = Site.is_local(node)
    def host(*command):
        argv = ['sudo', '-n', *command]
        if not local:
            argv = ['ssh', '-o', 'BatchMode=yes', node['user'] + '@' + address, *argv]
        return run(argv)
    nodes = json.loads(kubectl('get', 'nodes', '-o', 'json'))['items']
    current = next(n for n in nodes if any(a['address'] == address for a in n['status']['addresses']))
    name = current['metadata']['name']
    uid = current['metadata']['uid']
    if not any(o['kind'] == 'Node' and o['uid'] == uid for o in receipt['retainedObjects']):
        raise ValueError('CRI restart node is not in the retained UID inventory')
    def snapshot():
        pods = json.loads(kubectl('-n', 'kube-system', 'get', 'pods', '--field-selector=spec.nodeName=' + name, '-o', 'json'))['items']
        infrastructure = {p['metadata']['name']: {'uid': p['metadata']['uid'], 'containers': {c['name']: c.get('containerID') for c in p['status'].get('containerStatuses', [])}} for p in pods if p['metadata']['name'].startswith(('cilium-', 'csi-'))}
        containers = json.loads(host('crictl', '--runtime-endpoint', node['criEndpoint'], 'ps', '-o', 'json'))['containers']
        control = {c['metadata']['name']: c['id'] for c in containers if c['metadata']['name'] in ('kube-apiserver', 'etcd', 'kube-controller-manager', 'kube-scheduler')}
        # The control-plane node also runs the protected host services.
        services = host('systemctl', 'is-active', 'ollama', 'strata-orca', 'labweaver-proxy-tunnel').decode().splitlines() if local else []
        if local and (len(control) != 4 or services != ['active'] * 3):
            raise ValueError('control-plane containers or protected host services are not healthy')
        return {'infrastructure': infrastructure, 'controlPlaneContainers': control, 'protectedServices': services}
    path = private / 'cri-restarts.json'
    records = json.loads(path.read_text()) if path.exists() else []
    record = {'address': address, 'node': name, 'nodeUid': uid, 'service': service, 'startedAt': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()), 'before': snapshot(), 'proxyDropin': '/etc/systemd/system/' + service + '.service.d/zz-labweaver-v3-registry-proxy.conf'}
    if service == 'crio':
        record['killModeDropin'] = '/etc/systemd/system/crio.service.d/99-labweaver-v3-killmode.conf'
    records.append(record)
    def persist():
        from os import open as os_open, fdopen, O_WRONLY, O_CREAT, O_TRUNC, O_NOFOLLOW
        with fdopen(os_open(path, O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW, 0o600), 'w') as output:
            json.dump(records, output, indent=2)
    persist()
    try:
        if host('systemctl', 'show', service, '--property=ExecStop', '--property=ExecStopPost', '--value').strip():
            raise ValueError('CRI service has unreviewed stop hooks; refusing restart')
        host('systemctl', 'daemon-reload')
        if host('systemctl', 'show', service, '--property=KillMode', '--value').decode().strip() != 'process':
            raise ValueError('CRI restart must preserve child processes with KillMode=process')
        deadline = time.monotonic() + 120
        host('timeout', '105s', 'systemctl', 'restart', service)
        while True:
            try:
                ready = kubectl('--request-timeout=5s', 'get', '--raw=/readyz').decode().strip()
                observed = json.loads(kubectl('--request-timeout=5s', 'get', 'node', name, '-o', 'json'))
                if observed['metadata']['uid'] != uid:
                    raise ValueError('node identity changed during CRI restart')
                if time.monotonic() <= deadline and ready == 'ok' and any(c['type'] == 'Ready' and c['status'] == 'True' for c in observed['status']['conditions']):
                    break
            except RuntimeError:
                pass
            if time.monotonic() >= deadline:
                raise ValueError('STOP: control plane/node did not recover within two minutes')
            time.sleep(2)
        record['after'] = snapshot()
        if record['before'] != record['after']:
            raise ValueError('STOP: protected container/pod identities changed across CRI restart')
        record['readyz'] = ready
        record['proxyEnvironment'] = json.loads(host('python3', '/var/tmp/lw-v3-node-config.py', 'verify-registry-proxy', service, registry))
        record['nodeReady'] = True
        record['verified'] = True
    except Exception as error:
        record['failure'] = str(error)
        raise
    finally:
        persist()
