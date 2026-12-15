"""Validate the retained public listener and plan one-stage HAProxy transitions."""
import hashlib
import json
from pathlib import Path

from jinja2 import Environment, StrictUndefined

from cluster_site import STAGES

ENTRY = 'labweaver-public-entry'
RELOADED = 'labweaver.io/reloaded-sha256'


def active_pod(daemon, site, kubectl):
    pods = json.loads(kubectl('-n', ENTRY, 'get', 'pods', '-o', 'json'))['items']
    owned = [pod for pod in pods if any(owner['uid'] == daemon['metadata']['uid']
                                       for owner in pod['metadata'].get('ownerReferences', []))]
    if (len(owned) != 1 or not owned[0]['spec'].get('hostNetwork') or owned[0]['spec'].get('hostPID')
            or owned[0]['status'].get('podIP') != site.local_node['address']
            or owned[0]['spec']['nodeName'] != site.local_node['name']
            or owned[0]['metadata'].get('deletionTimestamp')
            or not any(c['type'] == 'Ready' and c['status'] == 'True' for c in owned[0]['status']['conditions'])):
        raise ValueError('expected a single ready hostNetwork public entry on the control-plane node')
    return owned[0]['metadata']


def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()


def preflight_source(vip, gateway_vip, source, proxy):
    """Return the socket source address for an entry preflight.

    Only the plain TLS readiness preflight against the shared Gateway VIP may
    let the kernel choose the source. Every dedicated entry VIP and every PROXY
    handshake must explicitly originate from the HAProxy node address so Cilium
    source policies and socket-LB agree on the peer.
    """
    if not proxy and vip == gateway_vip:
        return None
    return (source, 0)


def revision(cm):
    meta = cm['metadata']
    return ':'.join((meta['uid'], meta['resourceVersion'], digest(cm['data']['haproxy.cfg'])))


def template(site, vips, source, stages):
    text = Path(__file__).with_name('haproxy-public-entry.cfg.j2').read_text()
    render = Environment(undefined=StrictUndefined, trim_blocks=True, lstrip_blocks=True).from_string(text).render
    routes = [(site.portal(stage), 'portal_' + stage) for stage in STAGES] + [(site.keycloak, 'keycloak')]
    backends = [('portal_' + stage, vips[stage] if stage in stages else site.gateway_vip, stage in stages)
                for stage in STAGES] + [('keycloak', vips['keycloak'], True)]
    return render(gateway_vip=site.gateway_vip, sni_routes=routes, backends=backends, source=source).rstrip('\n') + '\n'


def current(cm, site, vips, source, approved):
    """Recognize the complete retained listener, including the Keycloak route.

    The original installation omitted the explicit source bind. It is accepted
    only on an otherwise exact PROXY server line, never on a public frontend.
    """
    if revision(cm) != approved:
        raise ValueError('entry UID, resourceVersion or approved config digest changed')
    previous = cm['data']['haproxy.cfg']
    active = cm['metadata'].get('annotations', {}).get(RELOADED)
    if active is not None and active != digest(previous):
        raise ValueError('entry content does not match the last confirmed reload')
    lines = previous.splitlines(keepends=True)
    actual = [(i, line.strip()) for i, line in enumerate(lines) if line.strip() and not line.lstrip().startswith('#')]
    baseline = template(site, vips, source, ())
    expected = [line.strip() for line in baseline.splitlines() if line.strip() and not line.lstrip().startswith('#')]
    if len(actual) != len(expected):
        raise ValueError('unrecognized public-entry directives')
    enabled = []
    slots = {}
    for index, ((number, line), canonical) in enumerate(zip(actual, expected)):
        if index and expected[index - 1].startswith('backend portal_'):
            key = expected[index - 1].removeprefix('backend portal_')
            proxy = 'server gateway ' + vips[key] + ':443 send-proxy-v2'
            slots[key] = (number, canonical, proxy + ' source ' + source)
            if line in (proxy, slots[key][2]):
                enabled.append(key)
                continue
        elif index and expected[index - 1] == 'backend keycloak':
            if line == canonical.removesuffix(' source ' + source):
                continue
        if line != canonical:
            raise ValueError('unrecognized public-entry directive at line ' + str(number + 1))
    if enabled != list(STAGES[:len(enabled)]):
        raise ValueError('live portals do not form an ordered rollout')
    return enabled, slots


def _replace_server_line(raw, canonical):
    indent = raw[:len(raw) - len(raw.lstrip())]
    ending = raw[len(raw.rstrip('\r\n')):]
    return indent + canonical + ending


def _bind_legacy_proxy_sources(previous, vips, source, enabled):
    """Canonicalize recognized legacy PROXY backends with the node source."""
    lines = previous.splitlines(keepends=True)
    backend = None
    for index, raw in enumerate(lines):
        stripped = raw.strip()
        if not stripped or stripped.startswith('#'):
            continue
        if stripped.startswith('backend '):
            backend = stripped.removeprefix('backend ')
            continue
        if backend == 'keycloak':
            legacy = 'server gateway ' + vips['keycloak'] + ':443 send-proxy-v2'
            if stripped == legacy:
                lines[index] = _replace_server_line(raw, legacy + ' source ' + source)
            backend = None
        elif backend and backend.startswith('portal_'):
            key = backend.removeprefix('portal_')
            if key in enabled:
                legacy = 'server gateway ' + vips[key] + ':443 send-proxy-v2'
                if stripped == legacy:
                    lines[index] = _replace_server_line(raw, legacy + ' source ' + source)
            backend = None
        else:
            backend = None
    return lines


def plan(cm, site, vips, source, stage, action, requested, approved):
    """Preserve every byte except legacy PROXY source binds and the selected portal."""
    enabled, slots = current(cm, site, vips, source, approved)
    previous = cm['data']['haproxy.cfg']
    lines = _bind_legacy_proxy_sources(previous, vips, source, enabled)
    if requested is not None and (not isinstance(requested, list) or requested != list(STAGES[:len(requested)])):
        raise ValueError('publicEntryProxyStages must be an ordered prefix of [dev, test, prod]')
    if action == 'entry-prepare':
        if stage in enabled or enabled + [stage] != list(STAGES[:len(enabled) + 1]):
            raise ValueError('prepare only the next inactive portal')
        if requested is not None and requested not in (enabled, enabled + [stage]):
            raise ValueError('preparation conflicts with the declared portal stages')
        requested = enabled + [stage]
    if requested is None:
        raise ValueError('entry check/switch requires explicit publicEntryProxyStages')
    if requested == enabled:
        if action == 'entry-check' and stage not in enabled:
            raise ValueError('declare the target stage before checking its PROXY listener')
        return enabled, enabled, ''.join(lines)
    if requested != enabled + [stage] and enabled != requested + [stage]:
        raise ValueError('advance or roll back only the named portal, one stage at a time')
    number, plain, proxied = slots[stage]
    lines[number] = '  ' + (proxied if stage in requested else plain) + '\n'
    return enabled, requested, ''.join(lines)


def check_policy(default, proxy):
    """Reject an open or misdirected rule, even if Cilium accepted its syntax."""
    selector = (default or {}).get('spec', {}).get('podSelector', {})
    spec = (proxy or {}).get('spec', {})
    pods = {'matchExpressions': [{'key': 'k8s:io.kubernetes.pod.namespace', 'operator': 'Exists'}]}
    deny = {'fromEndpoints': [pods], 'toPorts': [{'ports': [{'port': '8444', 'protocol': 'TCP'}]}]}
    if (not default or default['spec'].get('ingress') or default['spec'].get('policyTypes') != ['Ingress']
            or not any(rule['key'] == 'app' and rule['operator'] == 'In' and 'access-gateway' in rule['values']
                       for rule in selector.get('matchExpressions', []))
            or spec.get('endpointSelector') != {'matchLabels': {'app': 'access-gateway'}}
            or spec.get('ingress') or spec.get('ingressDeny') != [deny]
            or not any(c['type'] == 'Valid' and c['status'] == 'True' for c in proxy.get('status', {}).get('conditions', []))):
        raise ValueError('install the restricted gateway and service policies first')


def patch(cm, changes):
    """CAS the actual previously observed object, also on the reverse patch."""
    meta = cm['metadata']
    return [{'op': 'test', 'path': '/metadata/uid', 'value': meta['uid']},
            {'op': 'test', 'path': '/metadata/resourceVersion', 'value': meta['resourceVersion']}, *changes]
