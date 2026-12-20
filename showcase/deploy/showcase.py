#!/usr/bin/env python3
"""Idempotent manager for the independent showcase site labweaver.2018wzh.top.

Reuses the repository's formal mechanisms (see deploy/cluster-bootstrap.py:
public_issuer/cert/route/public_s3) without touching the retained HAProxy
entry, the stage portals, Keycloak, or any existing certificate:

  cert      namespace + namespaced copy of the trusted public-acme Issuer
            (Cloudflare DNS-01 token copied in memory, never printed) +
            a Certificate for this hostname only; waits until Ready.
  apply     cert + lw-static workloads + CAS-additive Gateway listener
            (static-tls, TLS passthrough) + TLSRoute. Requires
            --release-approved. Re-running converges; a divergent existing
            listener is refused, never replaced.
  rollback  deletes the TLSRoute and CAS-removes only the static listener.
            Requires --release-approved. Console/auth domains unaffected.
  check     reports listener/cert state and, with --probe, live HTTPS,
            /healthz and one HTTP Range request. Prints no secrets.

The Gateway listener name starts with "static-", which the ingress rebuild
in cluster-bootstrap.py now preserves next to "s3-" listeners.
"""

import argparse
import base64
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

HOST = 'labweaver.2018wzh.top'
NS = 'lw-static'
INGRESS_NS = 'lw-ingress'
GATEWAY = 'labweaver-public'
LISTENER = {
    'name': 'static-tls',
    'hostname': HOST,
    'port': 443,
    'protocol': 'TLS',
    'tls': {'mode': 'Passthrough'},
    'allowedRoutes': {
        'namespaces': {'from': 'Selector',
                       'selector': {'matchLabels': {'kubernetes.io/metadata.name': NS}}},
        'kinds': [{'group': 'gateway.networking.k8s.io', 'kind': 'TLSRoute'}],
    },
}
IMAGE_RE = re.compile(r'^harbor\.labweaver\.2018wzh\.top/labweaver/showcase:[^@\s]+@sha256:[0-9a-f]{64}$')

KUBECONFIG = os.environ.get('KUBECONFIG') or str(Path.home() / '.local/share/labweaver/rebuild-inputs/admin.conf')

def _no_proxy_value():
    entries = []
    for source in (os.environ.get('NO_PROXY', ''), os.environ.get('no_proxy', '')):
        entries += [e.strip() for e in source.split(',') if e.strip()]
    # API servers from the kubeconfig (host or IP) must never go via a proxy.
    try:
        kubeconfig_text = Path(KUBECONFIG).read_text()
    except OSError:
        kubeconfig_text = ''
    entries += re.findall(r'(?m)^\s*server:\s*https?://([^/:\s]+)', kubeconfig_text)
    entries += ['127.0.0.1', 'localhost', '.svc', '.cluster.local', '.' + HOST, '10.0.0.0/8']
    seen, out = set(), []
    for entry in entries:
        if entry not in seen:
            seen.add(entry)
            out.append(entry)
    return ','.join(out)

NO_PROXY_VALUE = _no_proxy_value()
ENV = {**os.environ, 'KUBECONFIG': KUBECONFIG, 'NO_PROXY': NO_PROXY_VALUE}
ENV['no_proxy'] = NO_PROXY_VALUE
for _k in ('http_proxy', 'https_proxy', 'HTTP_PROXY', 'HTTPS_PROXY'):
    ENV.pop(_k, None)


def kubectl(*args, data=None, check=True):
    # Secret-bearing payloads go to stdin only; nothing is echoed to logs.
    r = subprocess.run(['kubectl', *args], input=data, capture_output=True, env=ENV)
    if check and r.returncode:
        raise SystemExit(f'kubectl {" ".join(args[:3])} failed: {r.stderr.decode().strip()[:300]}')
    return r


def get(kind, name, ns=None):
    args = ['get', kind, name, '-o', 'json']
    if ns:
        args = ['-n', ns, *args]
    r = kubectl(*args, check=False)
    return json.loads(r.stdout) if r.returncode == 0 else None


def apply_obj(obj):
    data = json.dumps(obj).encode()
    kubectl('apply', '-f', '-', data=data)


def wait_for(desc, fn, timeout=300):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if fn():
            return
        time.sleep(5)
    raise SystemExit(f'timed out waiting for {desc}')


def cert_ready():
    c = get('certificate', 'static-public', NS)
    return bool(c and any(x.get('type') == 'Ready' and x.get('status') == 'True'
                          for x in c.get('status', {}).get('conditions', [])))


def ensure_cert():
    apply_obj({'apiVersion': 'v1', 'kind': 'Namespace', 'metadata': {
        'name': NS,
        'labels': {'app.kubernetes.io/part-of': 'showcase',
                   'pod-security.kubernetes.io/enforce': 'baseline'}}})

    # Copy the DNS-01 token from lw-ingress in memory (public_issuer pattern);
    # the value is never printed, logged, or written to disk here.
    src = get('secret', 'lw-cloudflare', INGRESS_NS)
    if not src:
        raise SystemExit('lw-cloudflare secret missing in lw-ingress')
    token = base64.b64decode(src['data']['api-token']).decode()
    mine = get('secret', 'lw-cloudflare', NS)
    if not mine or base64.b64decode(mine['data']['api-token']).decode() != token:
        apply_obj({'apiVersion': 'v1', 'kind': 'Secret',
                   'metadata': {'name': 'lw-cloudflare', 'namespace': NS},
                   'type': 'Opaque', 'stringData': {'api-token': token}})

    issuer = get('issuer', 'public-acme', INGRESS_NS)
    if not issuer:
        raise SystemExit('public-acme Issuer missing in lw-ingress')
    apply_obj({'apiVersion': issuer['apiVersion'], 'kind': 'Issuer',
               'metadata': {'name': 'public-acme', 'namespace': NS,
                            'annotations': {'labweaver.io/solver-config-sha256':
                                            hashlib.sha256(token.encode()).hexdigest()}},
               'spec': issuer['spec']})
    del token

    apply_obj({'apiVersion': 'cert-manager.io/v1', 'kind': 'Certificate',
               'metadata': {'name': 'static-public', 'namespace': NS},
               'spec': {'secretName': 'static-public-tls', 'dnsNames': [HOST],
                        'issuerRef': {'name': 'public-acme'}}})
    wait_for('static-public certificate Ready', cert_ready)
    print('cert: Ready for', HOST)


def gateway():
    g = get('gateway', GATEWAY, INGRESS_NS)
    if not g:
        raise SystemExit('shared Gateway missing')
    return g


def patch_gateway(ops):
    kubectl('-n', INGRESS_NS, 'patch', 'gateway', GATEWAY, '--type=json', '-p',
            json.dumps(ops), data=None)


def cas_ops(gateway_obj, tail):
    meta = gateway_obj['metadata']
    return [{'op': 'test', 'path': '/metadata/uid', 'value': meta['uid']},
            {'op': 'test', 'path': '/metadata/resourceVersion', 'value': meta['resourceVersion']},
            *tail]


def gateway_programmed():
    g = get('gateway', GATEWAY, INGRESS_NS)
    return bool(g and any(c.get('type') == 'Programmed' and c.get('status') == 'True'
                          for c in g.get('status', {}).get('conditions', [])))


def ensure_route():
    g = gateway()
    for listener in g['spec']['listeners']:
        if listener['name'] == LISTENER['name']:
            if listener != LISTENER:
                raise SystemExit('existing static-tls listener diverges; refusing to replace it')
            break
    else:
        patch_gateway(cas_ops(g, [{'op': 'add', 'path': '/spec/listeners/-', 'value': LISTENER}]))
    wait_for('Gateway Programmed', gateway_programmed)
    apply_obj({'apiVersion': 'gateway.networking.k8s.io/v1alpha2', 'kind': 'TLSRoute',
               'metadata': {'name': 'static', 'namespace': NS},
               'spec': {'parentRefs': [{'name': GATEWAY, 'namespace': INGRESS_NS,
                                        'sectionName': 'static-tls'}],
                        'hostnames': [HOST],
                        'rules': [{'backendRefs': [{'name': 'showcase', 'port': 8443}]}]}})


def workloads(image):
    deploy = {
        'apiVersion': 'apps/v1', 'kind': 'Deployment',
        'metadata': {'name': 'showcase', 'namespace': NS,
                     'labels': {'app': 'showcase', 'app.kubernetes.io/part-of': 'showcase'}},
        'spec': {
            'replicas': 2,
            'strategy': {'type': 'RollingUpdate',
                         'rollingUpdate': {'maxUnavailable': 0, 'maxSurge': 1}},
            'minReadySeconds': 5,
            'selector': {'matchLabels': {'app': 'showcase'}},
            'template': {
                'metadata': {'labels': {'app': 'showcase'}},
                'spec': {
                    'automountServiceAccountToken': False,
                    'securityContext': {
                        'runAsNonRoot': True, 'runAsUser': 101, 'runAsGroup': 101,
                        'fsGroup': 101,
                        'seccompProfile': {'type': 'RuntimeDefault'}},
                    'containers': [{
                        'name': 'showcase',
                        'image': image,
                        'command': ['/bin/sh', '/opt/showcase/run.sh'],
                        'ports': [{'name': 'https', 'containerPort': 8443}],
                        # No probe host: baseline PodSecurity forbids it, and
                        # kubelet HTTPS probes do not verify the certificate.
                        # nginx's only server block is the default server, so
                        # any SNI (incl. the Pod IP) is accepted.
                        'readinessProbe': {'httpGet': {'path': '/healthz', 'port': 8443,
                                                        'scheme': 'HTTPS'},
                                           'initialDelaySeconds': 3, 'periodSeconds': 5},
                        'livenessProbe': {'tcpSocket': {'port': 8443},
                                          'initialDelaySeconds': 10, 'periodSeconds': 15},
                        'resources': {'requests': {'cpu': '50m', 'memory': '64Mi'},
                                      'limits': {'cpu': '500m', 'memory': '256Mi'}},
                        'securityContext': {
                            'allowPrivilegeEscalation': False,
                            'readOnlyRootFilesystem': True,
                            'capabilities': {'drop': ['ALL']}},
                        'volumeMounts': [
                            {'name': 'tls', 'mountPath': '/etc/tls', 'readOnly': True},
                            {'name': 'tmp', 'mountPath': '/tmp'}],
                    }],
                    'volumes': [
                        {'name': 'tls', 'secret': {'secretName': 'static-public-tls'}},
                        {'name': 'tmp', 'emptyDir': {'medium': 'Memory', 'sizeLimit': '64Mi'}}],
                },
            },
        },
    }
    apply_obj(deploy)
    apply_obj({'apiVersion': 'v1', 'kind': 'Service',
               'metadata': {'name': 'showcase', 'namespace': NS},
               'spec': {'selector': {'app': 'showcase'},
                        'ports': [{'name': 'https', 'port': 8443, 'targetPort': 'https'}]}})
    apply_obj({'apiVersion': 'networking.k8s.io/v1', 'kind': 'NetworkPolicy',
               'metadata': {'name': 'showcase', 'namespace': NS},
               'spec': {'podSelector': {'matchLabels': {'app': 'showcase'}},
                        'policyTypes': ['Ingress', 'Egress'],
                        # Public static content behind the passthrough Gateway;
                        # TLS is mandatory (8443/ssl only). No egress except DNS.
                        'ingress': [{'ports': [{'port': 8443, 'protocol': 'TCP'}]}],
                        'egress': [{'to': [{'namespaceSelector': {'matchLabels': {
                            'kubernetes.io/metadata.name': 'kube-system'}}}],
                                    'ports': [{'port': 53, 'protocol': 'UDP'},
                                              {'port': 53, 'protocol': 'TCP'}]}]}})
    kubectl('-n', NS, 'rollout', 'status', 'deployment/showcase', '--timeout=5m')


def do_apply(args):
    if not IMAGE_RE.match(args.image or ''):
        raise SystemExit('--image must be harbor.../labweaver/showcase:<tag>@sha256:<64hex>')
    ensure_cert()
    workloads(args.image)
    ensure_route()
    print('apply: done (static-tls listener + TLSRoute + rollout)')


def do_rollback():
    kubectl('-n', NS, 'delete', 'tlsroute', 'static', '--ignore-not-found')
    g = gateway()
    for i, listener in enumerate(g['spec']['listeners']):
        if listener['name'] == LISTENER['name']:
            patch_gateway(cas_ops(g, [{'op': 'remove', 'path': f'/spec/listeners/{i}'}]))
            break
    wait_for('Gateway Programmed after rollback', gateway_programmed)
    print('rollback: TLSRoute and static-tls listener removed; other listeners untouched')


def do_check(args):
    g = get('gateway', GATEWAY, INGRESS_NS)
    names = [x['name'] for x in g['spec']['listeners']] if g else []
    print('gateway listeners:', ' '.join(names))
    print('static-tls present:', LISTENER['name'] in names)
    sec = get('secret', 'static-public-tls', NS)
    if sec and 'tls.crt' in sec.get('data', {}):
        crt = base64.b64decode(sec['data']['tls.crt'])
        r = subprocess.run(['openssl', 'x509', '-noout', '-dates', '-ext', 'subjectAltName'],
                           input=crt, capture_output=True)
        print('certificate:', r.stdout.decode().strip().replace('\n', ' '))
    else:
        print('certificate: absent')
    d = get('deployment', 'showcase', NS)
    print('deployment:', (f"replicas={d['status'].get('readyReplicas', 0)}/{d['spec']['replicas']}"
                            f" image={d['spec']['template']['spec']['containers'][0]['image']}")
          if d else 'absent')
    if args.probe:
        for path, extra in (('/healthz', []), (args.probe, ['-H', 'Range: bytes=0-1023'])):
            r = subprocess.run(['curl', '-sS', '-o', '/dev/null', '-D', '-',
                                '-w', 'code=%{http_code} type=%{content_type}\n',
                                *extra, f'https://{HOST}{path}'],
                               capture_output=True, text=True, env=ENV, timeout=30)
            keep = [ln for ln in (r.stdout + r.stderr).splitlines()
                    if ln.lower().startswith(('http/', 'content-range', 'content-type',
                                              'cache-control', 'code='))]
            print(f'probe {path}:', ' | '.join(keep) or (r.stderr.strip()[:200] or 'no response'))


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument('mode', choices=('cert', 'apply', 'rollback', 'check'))
    p.add_argument('--image', help='apply: digest-pinned showcase image')
    p.add_argument('--release-approved', action='store_true',
                   help='apply/rollback only: Main has approved the gateway change')
    p.add_argument('--probe', help='check: media path for a live Range probe, e.g. /film.mp4')
    args = p.parse_args()
    if args.mode in ('apply', 'rollback') and not args.release_approved:
        raise SystemExit(f'{args.mode} changes the shared Gateway; pass --release-approved after review')
    {'cert': lambda: (ensure_cert()),
     'apply': lambda: do_apply(args),
     'rollback': do_rollback,
     'check': lambda: do_check(args)}[args.mode]()


if __name__ == '__main__':
    main()
