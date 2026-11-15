#!/usr/bin/env python3
"""Independent primary-network checks around Cilium and attached-CNI changes.

baseline  record pre-existing Running Pods (UID, restarts, IP) and Cilium agent status
compare   fail if a baseline Pod changed IP or restarted (Cilium agents excluded)
connect   cross-worker pod-to-pod, pod-to-ClusterIP and DNS check from a throwaway
          namespace; each probe Pod must hold a Cilium-managed IP from its node's pool
restart-agent  replace the Cilium agent on one node (UID precondition) and wait Ready
Every created object is deleted with a UID precondition. Output is JSON evidence.
"""
import argparse
import ipaddress
import json
import os
from pathlib import Path
import subprocess
import time
import uuid

import yaml

ROOT = Path(__file__).resolve().parent


def kubectl(*args, stdin=None, check=True):
    result = subprocess.run(['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], *args], input=stdin, text=True, capture_output=True)
    if check and result.returncode:
        raise RuntimeError('kubectl ' + ' '.join(args[:3]) + ': ' + result.stderr.strip())
    return result.stdout


def get(*args):
    return json.loads(kubectl('get', *args, '-o', 'json'))


def save(path, data):
    temp = path.with_suffix(path.suffix + '.tmp')
    temp.write_text(json.dumps(data, indent=1, sort_keys=True))
    temp.chmod(0o600)
    temp.replace(path)


def cilium_component(pod):
    return pod['metadata'].get('labels', {}).get('app.kubernetes.io/part-of') == 'cilium'


def agents():
    pods = get('pods', '-n', 'kube-system', '-l', 'k8s-app=cilium')['items']
    nodes = get('nodes')['items']
    status = {}
    for pod in pods:
        brief = kubectl('-n', 'kube-system', 'exec', pod['metadata']['name'], '-c', 'cilium-agent', '--', 'cilium-dbg', 'status', '--brief', check=False).strip()
        status[pod['spec']['nodeName']] = {'pod': pod['metadata']['name'], 'uid': pod['metadata']['uid'], 'status': brief}
    if set(status) != {n['metadata']['name'] for n in nodes} or any(s['status'] != 'OK' for s in status.values()):
        raise RuntimeError('Cilium agents not all OK: ' + json.dumps(status))
    return status


def running_pods():
    result = {}
    for pod in get('pods', '-A')['items']:
        if pod['status'].get('phase') != 'Running' or cilium_component(pod):
            continue
        result[pod['metadata']['uid']] = {'pod': pod['metadata']['namespace'] + '/' + pod['metadata']['name'], 'node': pod['spec'].get('nodeName'),
                                          'ip': pod['status'].get('podIP'), 'restarts': sum(c.get('restartCount', 0) for c in pod['status'].get('containerStatuses', []))}
    return result


def compare(baseline):
    now = running_pods()
    changed = [{'uid': u, **b, 'now': now[u]} for u, b in baseline['pods'].items() if u in now and (now[u]['ip'] != b['ip'] or now[u]['restarts'] != b['restarts'])]
    gone = sorted(b['pod'] for u, b in baseline['pods'].items() if u not in now)
    return {'pods': len(baseline['pods']), 'unchanged': len(baseline['pods']) - len(changed) - len(gone), 'changed': changed, 'gone': gone}


def delete_uid(path, uid, kind_wait):
    body = json.dumps({'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': uid}})
    kubectl('delete', '--raw=' + path, '-f', '-', stdin=body)
    kubectl('wait', kind_wait, '--for=delete', '--timeout=3m', check=False)


def connect(workers):
    image = yaml.safe_load((ROOT / '../../versions.lock.yml').resolve().read_text())['test_images']['busybox']
    ns = 'lw-netcheck-' + uuid.uuid4().hex[:10]
    created = json.loads(kubectl('create', '-o', 'json', '-f', '-', stdin=json.dumps({'apiVersion': 'v1', 'kind': 'Namespace', 'metadata': {'name': ns, 'labels': {
        'app.kubernetes.io/part-of': 'labweaver-infrastructure', 'pod-security.kubernetes.io/enforce': 'restricted'}}})))
    evidence = {'namespace': ns, 'namespaceUid': created['metadata']['uid'], 'pods': {}, 'checks': []}
    try:
        pools = {n['metadata']['name']: n['spec']['ipam']['podCIDRs'] for n in get('ciliumnodes')['items']}
        short = {node: 'w' + str(index) for index, node in enumerate(workers)}
        for node in workers:
            labels = {'app': 'netcheck-' + short[node]}
            kubectl('create', '-f', '-', stdin=json.dumps({'apiVersion': 'v1', 'kind': 'Pod', 'metadata': {'name': 'server-' + short[node], 'namespace': ns, 'labels': labels}, 'spec': {
                'nodeSelector': {'kubernetes.io/hostname': node}, 'automountServiceAccountToken': False, 'restartPolicy': 'Never', 'activeDeadlineSeconds': 600,
                'securityContext': {'runAsNonRoot': True, 'runAsUser': 65534, 'runAsGroup': 65534, 'seccompProfile': {'type': 'RuntimeDefault'}},
                'containers': [{'name': 'httpd', 'image': image, 'command': ['sh', '-c', 'mkdir -p /tmp/srv && echo ' + short[node] + ' > /tmp/srv/index.html && exec httpd -f -p 8080 -h /tmp/srv'],
                                'ports': [{'containerPort': 8080}], 'resources': {'requests': {'cpu': '10m', 'memory': '16Mi'}, 'limits': {'cpu': '100m', 'memory': '64Mi'}},
                                'securityContext': {'allowPrivilegeEscalation': False, 'capabilities': {'drop': ['ALL']}}}]}}))
            kubectl('create', '-f', '-', stdin=json.dumps({'apiVersion': 'v1', 'kind': 'Service', 'metadata': {'name': 'svc-' + short[node], 'namespace': ns},
                                                          'spec': {'selector': labels, 'ports': [{'port': 8080, 'targetPort': 8080}]}}))
        kubectl('-n', ns, 'wait', 'pod', '--all', '--for=condition=Ready', '--timeout=3m')
        for node in workers:
            pod = get('pod', '-n', ns, 'server-' + short[node])
            cep = get('ciliumendpoint', '-n', ns, 'server-' + short[node])
            ceps = [a['ipv4'] for a in cep['status']['networking']['addressing'] if a.get('ipv4')]
            ip = pod['status']['podIP']
            inpool = any(ipaddress.ip_address(ip) in ipaddress.ip_network(c) for c in pools[node])
            if ip not in ceps or not inpool:
                raise RuntimeError('probe Pod on ' + node + ' lacks a Cilium IP from its node pool: ' + ip)
            evidence['pods'][node] = {'ip': ip, 'ciliumEndpoint': ceps, 'nodePool': pools[node],
                                      'clusterIP': get('service', '-n', ns, 'svc-' + short[node])['spec']['clusterIP']}
        for src, dst in ((a, b) for a in workers for b in workers if a != b):
            s, d = short[src], short[dst]
            for kind, target in (('pod', evidence['pods'][dst]['ip']), ('clusterIP', evidence['pods'][dst]['clusterIP']), ('dns', 'svc-' + d + '.' + ns + '.svc.cluster.local')):
                out = kubectl('-n', ns, 'exec', 'server-' + s, '--', 'wget', '-q', '-O-', '-T', '5', 'http://' + target + ':8080/', check=False).strip()
                evidence['checks'].append({'from': src, 'to': dst, 'kind': kind, 'target': target, 'ok': out == d})
        if not all(c['ok'] for c in evidence['checks']):
            raise RuntimeError('connectivity failed: ' + json.dumps([c for c in evidence['checks'] if not c['ok']]))
    finally:
        delete_uid('/api/v1/namespaces/' + ns, created['metadata']['uid'], 'namespace/' + ns)
    return evidence


def restart_agent(node):
    old = [p for p in get('pods', '-n', 'kube-system', '-l', 'k8s-app=cilium')['items'] if p['spec']['nodeName'] == node]
    if len(old) != 1:
        raise RuntimeError('expected one Cilium agent on ' + node)
    uid = old[0]['metadata']['uid']
    delete_uid('/api/v1/namespaces/kube-system/pods/' + old[0]['metadata']['name'], uid, 'pod/' + old[0]['metadata']['name'] + ' -n kube-system')
    deadline = time.monotonic() + 300
    while time.monotonic() < deadline:
        new = [p for p in get('pods', '-n', 'kube-system', '-l', 'k8s-app=cilium')['items'] if p['spec']['nodeName'] == node and p['metadata']['uid'] != uid]
        if new and any(c['type'] == 'Ready' and c['status'] == 'True' for c in new[0]['status'].get('conditions', [])):
            # A just-Ready agent can briefly report a controller error (observed on a worker:
            # "sync-to-k8s-ciliumendpoint ... DoFunc is nil") before settling; require all
            # agents OK within the same deadline instead of a single sample.
            while True:
                try:
                    return {'node': node, 'oldUid': uid, 'newUid': new[0]['metadata']['uid'], 'agents': agents()}
                except RuntimeError:
                    if time.monotonic() >= deadline:
                        raise
                    time.sleep(5)
        time.sleep(3)
    raise RuntimeError('replacement Cilium agent not Ready on ' + node)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('action', choices=['baseline', 'compare', 'connect', 'restart-agent'])
    parser.add_argument('--evidence', required=True, type=Path)
    parser.add_argument('--baseline', type=Path)
    parser.add_argument('--workers', type=lambda value: value.split(','), help='comma-separated site worker node names (connect, restart-agent)')
    parser.add_argument('--node')
    args = parser.parse_args()
    if args.action in ('connect', 'restart-agent') and (not args.workers or len(args.workers) < 2):
        parser.error('connect/restart-agent require --workers with at least two site worker names')
    if args.action == 'restart-agent' and args.node not in args.workers:
        parser.error('--node must be one of --workers')
    if args.action == 'baseline':
        data = {'agents': agents(), 'pods': running_pods()}
    elif args.action == 'compare':
        data = {'agents': agents(), **compare(json.loads(args.baseline.read_text()))}
    elif args.action == 'connect':
        data = connect(args.workers)
    else:
        data = restart_agent(args.node)
    save(args.evidence, data)
    if args.action == 'compare' and data['changed']:
        raise SystemExit('STOP: pre-existing Pods changed IP or restarted: ' + json.dumps(data['changed']))
    summary = {k: v for k, v in data.items() if k in ('agents', 'pods', 'unchanged', 'gone', 'checks', 'newUid')}
    if isinstance(summary.get('pods'), dict):
        summary['pods'] = len(summary['pods'])
    if 'agents' in summary:
        summary['agents'] = {n: a['status'] for n, a in summary['agents'].items()}
    print(json.dumps(summary, sort_keys=True))


if __name__ == '__main__':
    main()
