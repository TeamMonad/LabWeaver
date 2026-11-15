#!/usr/bin/env python3
"""Fresh attached-CNI installation only; never adopts or removes existing CNIs.
Invoked by v3-attached-networks.yml, not by normal application workers.
"""
import argparse
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import subprocess
import tarfile
import time
import uuid

import yaml
from kubernetes import client, config, dynamic

ROOT = Path(__file__).resolve().parent
LOCK = yaml.safe_load((ROOT / '../../versions.lock.yml').resolve().read_text())['attached_networks']
WORKLOADS = {'Deployment', 'DaemonSet', 'StatefulSet', 'Job'}
# Ranges the Kube-OVN default/join subnets must never claim: Cilium cluster-pool,
# Headscale CGNAT clients, the planned access-network block and node Docker bridges.
RESERVED = [ipaddress.ip_network(n) for n in ('10.0.0.0/8', '100.64.0.0/10', '172.16.0.0/16')] + \
    [ipaddress.ip_network('172.%d.0.0/16' % n) for n in range(17, 25)]
MULTUS_RESOURCES = {'requests': {'cpu': '100m', 'memory': '128Mi'}, 'limits': {'cpu': '500m', 'memory': '512Mi'}}


def ranges(facts, live_service_cidr):
    """Validate the protected Kube-OVN range facts and return the chart --set values."""
    default, join, service = (ipaddress.ip_network(facts[k]) for k in ('defaultCidr', 'joinCidr', 'serviceCidr'))
    for name, net in (('defaultCidr', default), ('joinCidr', join)):
        clash = [str(r) for r in RESERVED if net.overlaps(r)]
        if clash or net.version != 4:
            raise RuntimeError(name + ' ' + str(net) + ' overlaps reserved ranges ' + ', '.join(clash))
    if default.overlaps(join) or default.overlaps(service) or join.overlaps(service):
        raise RuntimeError('Kube-OVN default, join and service ranges must be disjoint')
    if str(service) != live_service_cidr:
        raise RuntimeError('serviceCidr ' + str(service) + ' differs from kube-apiserver ' + live_service_cidr)
    return {'ipv4.POD_CIDR': str(default), 'ipv4.POD_GATEWAY': str(next(default.hosts())), 'ipv4.JOIN_CIDR': str(join), 'ipv4.SVC_CIDR': str(service)}


def command(*args, stdin=None):
    return subprocess.run(args, input=stdin, text=True, check=True, capture_output=True).stdout


def api():
    # Requiring an explicit config prevents accidentally targeting a developer's context.
    config.load_kube_config(config_file=os.environ['KUBECONFIG'])
    configuration = client.Configuration.get_default_copy()
    # The client reads HTTPS_PROXY from the environment but not NO_PROXY; without this the
    # API server is dialled through the operator's HTTP proxy and the TLS handshake fails.
    configuration.no_proxy = os.environ.get('NO_PROXY') or os.environ.get('no_proxy')
    return dynamic.DynamicClient(client.ApiClient(configuration))


def objects(chart_ranges, central, central_address):
    chart = ROOT / 'kube-ovn-v1.17.0.tgz'
    multus = ROOT / 'multus-v4.3.2.yml'
    for path, checksum in [(chart, LOCK['kube_ovn']['chart_sha256']), (multus, LOCK['multus']['manifest_sha256'])]:
        if hashlib.sha256(path.read_bytes()).hexdigest() != checksum:
            raise RuntimeError('attached-network input checksum mismatch')
    with tarfile.open(chart) as archive:
        values = yaml.safe_load(archive.extractfile('kube-ovn/values.yaml'))
        template = archive.extractfile('kube-ovn/templates/ovncni-ds.yaml').read().decode()
        if values['cni_conf']['NON_PRIMARY_CNI'] is not False or '.Values.cni_conf.NON_PRIMARY_CNI' not in template:
            raise RuntimeError('unrecognized non-primary chart schema')
    rendered = command('helm', 'template', 'lw-attached', str(chart), '--namespace', 'kube-system',
                       '--set', 'MASTER_NODES=' + central_address,
                       '--set', 'MASTER_NODES_LABEL=kubernetes.io/hostname=' + central,
                       '--set', 'cni_conf.NON_PRIMARY_CNI=true',
                       '--set', 'cni_conf.INSTALL_CNI_PLUGINS=false',
                       '--set-string', 'cni_conf.CNI_CONFIG_PRIORITY=90',
                       '--set', 'func.ENABLE_NP=false', '--set', 'func.ENABLE_LB=false',
                       '--set', 'func.ENABLE_NAT_GW=false',
                       *[arg for key, value in sorted(chart_ranges.items()) for arg in ('--set-string', key + '=' + value)])
    docs = list(yaml.safe_load_all(multus.read_text())) + list(yaml.safe_load_all(rendered))
    result = []
    for obj in docs:
        if not obj or 'helm.sh/hook' in obj.get('metadata', {}).get('annotations', {}):
            continue  # Never run the upstream global finalizer-removal hook.
        obj['metadata'].setdefault('labels', {})['labweaver.io/component'] = 'attached-network'
        if obj['kind'] in WORKLOADS:
            spec = obj['spec']['template']['spec']
            spec['nodeSelector'] = {'kubernetes.io/hostname': central}
            # Keep central/controller placement pinned to the central node on expansion.
            for container in spec.get('containers', []) + spec.get('initContainers', []):
                if obj['metadata']['name'] == 'kube-multus-ds':
                    container['image'] = LOCK['multus']['image']
                elif container.get('image') == 'docker.io/kubeovn/kube-ovn:v1.17.0':
                    container['image'] = LOCK['kube_ovn']['image']
            if obj['metadata']['name'] == 'kube-multus-ds':
                # Upstream's 50Mi limit OOM-kills the thick-plugin daemon when several Pods
                # start at once on a node (observed 6x on one worker), stalling every CNI ADD there.
                for container in spec['containers']:
                    if container['name'] == 'kube-multus':
                        container['resources'] = MULTUS_RESOURCES
        result.append(obj)
    return result


def resource(api_client, obj):
    return api_client.resources.get(api_version=obj['apiVersion'], kind=obj['kind'])


def kwargs(obj):
    result = {'name': obj['metadata']['name']}
    if 'namespace' in obj['metadata']:
        result['namespace'] = obj['metadata']['namespace']
    return result


def save(path, data):
    temp = path.with_suffix('.tmp')
    temp.write_text(json.dumps(data))
    temp.chmod(0o600)
    temp.replace(path)


def ready_cilium(kube):
    pods = kube.resources.get(api_version='v1', kind='Pod').get(namespace='kube-system', label_selector='k8s-app=cilium').to_dict()['items']
    nodes = kube.resources.get(api_version='v1', kind='Node').get().to_dict()['items']
    if len(pods) != len(nodes) or any(not any(c['type'] == 'Ready' and c['status'] == 'True' for c in p['status'].get('conditions', [])) for p in pods):
        raise RuntimeError('a Ready Cilium agent is required on every node')


def primary_ips(kube):
    pods = kube.resources.get(api_version='v1', kind='Pod').get().to_dict()['items']
    return {p['metadata']['uid']: p['status']['podIP'] for p in pods if not p['spec'].get('hostNetwork') and p['status'].get('podIP')}


def verify(kube, nodes, journal):
    ready_cilium(kube)
    pod_api = kube.resources.get(api_version='v1', kind='Pod')
    cep_api = kube.resources.get(api_version='cilium.io/v2', kind='CiliumEndpoint')
    for node in nodes:
        probe = {'apiVersion': 'v1', 'kind': 'Pod', 'metadata': {'name': 'lw-attached-check-' + node, 'namespace': 'kube-system'},
                 'spec': {'nodeSelector': {'kubernetes.io/hostname': node}, 'restartPolicy': 'Never',
                          'containers': [{'name': 'probe', 'image': yaml.safe_load((ROOT / '../../versions.lock.yml').resolve().read_text())['test_images']['busybox'], 'command': ['sleep', '180']} ]}}
        created = pod_api.create(body=probe).to_dict()
        journal['created'].append(created)
        save(journal['path'], {k: v for k, v in journal.items() if k != 'path'})
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            pod = pod_api.get(**kwargs(probe)).to_dict()
            if pod['status'].get('phase') == 'Running':
                try:
                    cep = cep_api.get(**kwargs(probe)).to_dict()
                    # to_dict() returns None (not a missing key) for unset status fields.
                    addressing = ((cep.get('status') or {}).get('networking') or {}).get('addressing') or []
                    ips = [ip['ipv4'] for ip in addressing if ip.get('ipv4')]
                    if pod['status'].get('podIP') in ips:
                        break
                except dynamic.exceptions.NotFoundError:
                    pass
            time.sleep(2)
        else:
            raise RuntimeError('new probe does not have a Cilium-managed primary IP: ' + node)
        # Record the actual immutable Pod/Cilium address evidence, not just readiness.
        journal.setdefault('evidence', []).append({'node': node, 'podUid': pod['metadata']['uid'], 'podIP': pod['status']['podIP'], 'ciliumIPs': ips})
        save(journal['path'], {k: v for k, v in journal.items() if k != 'path'})
        pod_api.delete(**kwargs(probe), body={'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': created['metadata']['uid']}})
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            try:
                pod_api.get(**kwargs(probe))
            except dynamic.exceptions.NotFoundError:
                break
            time.sleep(1)
        else:
            raise RuntimeError('verification Pod still terminating')
    ready_cilium(kube)
    current = primary_ips(kube)
    if any(current[uid] != ip for uid, ip in journal['primaryIPs'].items() if uid in current):
        raise RuntimeError('existing Pod primary IP changed')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('action', choices=['prepare', 'canary', 'expand', 'rollback'])
    parser.add_argument('--journal', required=True, type=Path)
    parser.add_argument('--ranges', type=Path, help='protected JSON {defaultCidr, joinCidr, serviceCidr} (prepare)')
    parser.add_argument('--central', help='attached-network-central node name (prepare)')
    parser.add_argument('--central-address', help='attached-network-central node address (prepare)')
    parser.add_argument('--nodes', type=lambda value: value.split(','), help='comma-separated node names verified by this phase (canary/expand)')
    parser.add_argument('--placement', type=lambda value: value.split(','), help='comma-separated node names the DaemonSets extend to (expand)')
    args = parser.parse_args()
    kube = api()
    if args.action == 'prepare':
        ready_cilium(kube)
        if args.ranges is None:
            raise RuntimeError('prepare requires the protected Kube-OVN range facts (--ranges)')
        apiservers = kube.resources.get(api_version='v1', kind='Pod').get(namespace='kube-system', label_selector='component=kube-apiserver').to_dict()['items']
        flags = [a.split('=', 1)[1] for p in apiservers for a in p['spec']['containers'][0]['command'] if a.startswith('--service-cluster-ip-range=')]
        if len(set(flags)) != 1:
            raise RuntimeError('cannot read the single live kube-apiserver service range')
        chart_ranges = ranges(json.loads(args.ranges.read_text()), flags[0])
        if not args.central or not args.central_address:
            raise RuntimeError('prepare requires --central and --central-address from the deployment-site file')
        docs = objects(chart_ranges, args.central, args.central_address)
        # Reject existing owned-name collisions before any mutation, including CRDs.
        for obj in docs:
            try:
                resource(kube, obj).get(**kwargs(obj))
            except (dynamic.exceptions.NotFoundError, dynamic.exceptions.ResourceNotFoundError):
                continue
            raise RuntimeError('pre-existing attached-network object; fresh install refuses adoption: ' + obj['metadata']['name'])
        if args.journal.exists():
            raise RuntimeError('journal already exists; review prior attempt before retry')
        save(args.journal, {'created': [], 'manifests': docs, 'primaryIPs': primary_ips(kube)})
        return
    journal = json.loads(args.journal.read_text())
    journal['path'] = args.journal
    if args.action == 'canary':
        for obj in journal['manifests']:
            created = resource(kube, obj).create(body=obj).to_dict()
            journal['created'].append(created)
            save(args.journal, {k: v for k, v in journal.items() if k != 'path'})
            if obj['kind'] == 'CustomResourceDefinition':
                deadline = time.monotonic() + 90
                while time.monotonic() < deadline:
                    crd = resource(kube, obj).get(**kwargs(obj)).to_dict()
                    if any(c['type'] == 'Established' and c['status'] == 'True' for c in (crd.get('status') or {}).get('conditions') or []):
                        break
                    time.sleep(1)
                else:
                    raise RuntimeError('CRD not Established')
        for ds in ['kube-multus-ds', 'kube-ovn-cni', 'ovs-ovn']:
            command('kubectl', 'rollout', 'status', '-n', 'kube-system', 'daemonset/' + ds, '--timeout=240s')
        for deployment in ['ovn-central', 'kube-ovn-controller']:
            command('kubectl', 'rollout', 'status', '-n', 'kube-system', 'deployment/' + deployment, '--timeout=240s')
        verify(kube, args.nodes, journal)
    elif args.action == 'expand':
        if not journal.get('evidence'):
            raise RuntimeError('canary evidence missing')
        if not args.placement or not args.nodes:
            raise RuntimeError('expand requires --placement and --nodes from the deployment-site file')
        placement = {'nodeSelector': {'kubernetes.io/os': 'linux', 'kubernetes.io/hostname': None}, 'affinity': {'nodeAffinity': {'requiredDuringSchedulingIgnoredDuringExecution': {'nodeSelectorTerms': [{'matchExpressions': [{'key': 'kubernetes.io/hostname', 'operator': 'In', 'values': args.placement}]}]}}}}
        for step, obj in expand_plan(journal['created']):
            if step == 'patch':
                resource(kube, obj).patch(**kwargs(obj), body={'metadata': {'uid': obj['metadata']['uid']}, 'spec': {'template': {'spec': placement}}}, content_type='application/merge-patch+json')
            else:
                command('kubectl', 'rollout', 'status', '-n', 'kube-system', 'daemonset/' + obj['metadata']['name'], '--timeout=300s')
        verify(kube, args.nodes, journal)
    else:
        rollback(kube, journal['created'])


def expand_plan(created):
    """Extend every DaemonSet first, then wait for each: kube-ovn-cni only becomes Ready
    once ovs-ovn runs on the same node, so a serial patch-and-wait in creation order
    (kube-ovn-cni before ovs-ovn) times out on the new node."""
    daemonsets = [o for o in created if o['kind'] == 'DaemonSet']
    return [('patch', o) for o in daemonsets] + [('wait', o) for o in daemonsets]


def rollback_plan(created):
    """Teardown order: first every instance of a CRD this run created (the Kube-OVN
    controller is still running and clears its finalizers on them), then the other
    journaled objects newest first (controllers included), and the CRDs last."""
    crds = [o for o in created if o['kind'] == 'CustomResourceDefinition']
    return ([('instances', c) for c in crds] +
            [('object', o) for o in reversed(created) if o['kind'] != 'CustomResourceDefinition'] +
            [('object', c) for c in reversed(crds)])


def gone(kube, obj):
    try:
        resource(kube, obj).get(**kwargs(obj))
    except (dynamic.exceptions.NotFoundError, dynamic.exceptions.ResourceNotFoundError):
        return True
    return False


def delete_uid(kube, obj, api=None):
    body = {'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': obj['metadata']['uid']}, 'propagationPolicy': 'Foreground'}
    try:
        (api or resource(kube, obj)).delete(**kwargs(obj), body=body)
    except dynamic.exceptions.NotFoundError:
        pass


def rollback(kube, created):
    for step, obj in rollback_plan(created):
        if step == 'instances':
            # The CRD was created by this run, so every instance of it belongs to this run.
            if gone(kube, obj):
                continue
            spec = obj['spec']
            version = next(v['name'] for v in spec['versions'] if v.get('storage'))
            api = kube.resources.get(api_version=spec['group'] + '/' + version, kind=spec['names']['kind'])
            items = api.get().to_dict()['items']
            for item in items:
                delete_uid(kube, item, api)
            deadline = time.monotonic() + 180
            while api.get().to_dict()['items'] and time.monotonic() < deadline:
                time.sleep(2)
            if api.get().to_dict()['items']:
                raise RuntimeError(spec['names']['plural'] + '.' + spec['group'] + ' instances still terminating while their controller runs; nothing else deleted')
        else:
            delete_uid(kube, obj)
    deadline = time.monotonic() + 180
    remaining = list(created)
    while remaining and time.monotonic() < deadline:
        remaining = [o for o in remaining if not gone(kube, o)]
        if remaining:
            time.sleep(2)
    if remaining:
        raise RuntimeError('attached objects still terminating; no finalizer removal or primary-CNI cleanup authorized')
    # Never remove finalizers, Cilium resources, storage roots, host services,
    # or global CNI directories. Ansible removes only the two added config files.


if __name__ == '__main__':
    main()
