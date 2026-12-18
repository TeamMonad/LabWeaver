"""Deployment-site facts: the single source of hostnames, addresses and node roles.

Read from the protected, non-secret `$LABWEAVER_BOOTSTRAP_VARS` file: its `site:` section
plus the existing top-level `gatewayVip` and `nodes` lists (documented in
deploy/site.example.yaml and docs/deployment/cluster-v3.md). No code default embeds a site.

CLI (used by `cargo xtask cluster`):
  python3 -I deploy/cluster_site.py validate --config <file>
  python3 -I deploy/cluster_site.py export --stage <dev|test|prod> --config <file>
"""
import argparse
import copy
import ipaddress
import json
from pathlib import Path
import re
import sys
from urllib.parse import urlsplit

import yaml

ROOT = Path(__file__).resolve().parents[1]
STAGES = ('dev', 'test', 'prod')
# Stage artifact store layout: Resource's s3 settings and the public S3 proxy (its
# browser-upload location and body limit) both render from this one definition.
# M12 backup repositories: the Resource worker's per-Volume restic repositories
# and the Headscale SQLite CronJob write here (S3 paths under projects/ and
# headscale/), separate from the user-visible artifact bucket.
BACKUP_STORE = {'bucket': 'backups'}
# 50 GiB: the largest accepted single image upload (project VM disks and container
# archives), in bytes.
ARTIFACT_STORE = {'bucket': 'artifacts', 'objectPrefix': 'resources/', 'maxObjectBytes': 50 * 1024 ** 3}
ROLES = ('control-plane', 'worker', 'gpu', 'vfio-gpu', 'data-disk', 'attached-network-central')
HOSTNAME = re.compile(r'^(?=.{1,253}$)[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)+$')
NODE_NAME = re.compile(r'^[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$')
PCI_ADDRESS = re.compile(r'^[0-9a-f]{4}:[0-9a-f]{2}:[0-9a-f]{2}\.[0-7]$')
UUID = re.compile(r'^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$')

# Harbor adapters for anonymous public upstreams. The generic Docker Registry
# adapter uses the OCI endpoint directly (no Google service-account credentials).
HARBOR_PROXY_UPSTREAMS = {
    'docker.io': ('docker-hub', 'https://hub.docker.com'),
    'gcr.io': ('docker-registry', 'https://gcr.io'),
    'ghcr.io': ('github-ghcr', 'https://ghcr.io'),
    'mcr.microsoft.com': ('docker-registry', 'https://mcr.microsoft.com'),
}


class SiteError(ValueError):
    pass


def _value(data, path):
    for key in path.split('.'):
        if not isinstance(data, dict) or data.get(key) in (None, '', [], {}):
            return None
        data = data[key]
    return data


def _ip(value):
    try:
        ipaddress.ip_address(str(value))
        return True
    except ValueError:
        return False


def _mirror_origin(value):
    if not isinstance(value, str) or not re.fullmatch(r'https://[a-z0-9.-]+(?::[0-9]+)?', value):
        return False
    try:
        url = urlsplit(value)
        return bool(HOSTNAME.fullmatch(url.hostname)) and (url.port is None or url.port > 0)
    except ValueError:
        return False


def validate(config):
    """Raise one SiteError naming every missing or invalid key."""
    missing, invalid = [], []
    hostnames = ['site.registry', 'site.keycloak', 'site.dnsZone']
    hostnames += ['site.stages.%s.%s' % (stage, key) for stage in STAGES for key in ('portal', 's3')]
    # M10 experiment network: one public Headscale hostname per stage.
    hostnames += ['site.vpn.%s' % stage for stage in STAGES]
    for path in hostnames + ['site.publicAddress', 'site.nodeCidrs', 'site.egressProbeUrl', 'gatewayVip', 'nodes']:
        if _value(config, path) is None:
            missing.append(path)
    for path in hostnames:
        value = _value(config, path)
        if value is not None and not (isinstance(value, str) and HOSTNAME.match(value)):
            invalid.append(path + ' (lowercase DNS hostname)')
    for path in ('site.publicAddress', 'gatewayVip'):
        value = _value(config, path)
        if value is not None and not _ip(value):
            invalid.append(path + ' (IP address)')
    # M12 public entry VIPs and backup node (optional here; the ingress and
    # backup actions require their own keys and fail with a precise message).
    gateways = config.get('accessGatewayVip') if isinstance(config, dict) else None
    if gateways is not None and (not isinstance(gateways, dict) or any(not _ip(gateways.get(stage)) for stage in STAGES)):
        invalid.append('accessGatewayVip (map of stage to IP address)')
    keycloak_vip = config.get('keycloakVip') if isinstance(config, dict) else None
    if keycloak_vip is not None and not _ip(keycloak_vip):
        invalid.append('keycloakVip (IP address)')
    backup_node = config.get('backupNodeAddress') if isinstance(config, dict) else None
    if backup_node is not None and not _ip(backup_node):
        invalid.append('backupNodeAddress (IP address)')
    cidrs = _value(config, 'site.nodeCidrs')
    if cidrs is not None:
        try:
            if not isinstance(cidrs, list):
                raise ValueError
            for cidr in cidrs:
                ipaddress.ip_network(str(cidr))
        except ValueError:
            invalid.append('site.nodeCidrs (list of CIDRs)')
    probe = _value(config, 'site.egressProbeUrl')
    if probe is not None and not str(probe).startswith('https://'):
        invalid.append('site.egressProbeUrl (https URL)')
    proxy = _value(config, 'site.egressProxy')
    if proxy is not None:
        if not isinstance(proxy, dict) or not _ip(proxy.get('host')) or not isinstance(proxy.get('port'), int) or not 0 < proxy['port'] < 65536:
            invalid.append('site.egressProxy ({host: IP, port: 1-65535})')

    # M10 experiment access network: one Kube-OVN Vpc block per stage; its first
    # /27 becomes the route subnet the access-router attaches to.
    access_blocks = []
    for stage in STAGES:
        path = 'site.accessNetwork.%s' % stage
        value = _value(config, path)
        if value is None:
            missing.append(path)
            continue
        try:
            block = ipaddress.ip_network(str(value), strict=True)
            if block.version != 4 or block.prefixlen > 24:
                raise ValueError
        except ValueError:
            invalid.append(path + ' (IPv4 network CIDR, no longer than /24)')
            continue
        access_blocks.append(block)
    for index, block in enumerate(access_blocks):
        if any(block.overlaps(other) for other in access_blocks[index + 1:]):
            invalid.append('site.accessNetwork (stage blocks must not overlap)')
            break
    # Optional site-reserved ranges (e.g. host Docker pools) that custom
    # attached networks must never overlap; canonical, mutually disjoint and
    # disjoint from the access-network blocks.
    reserved = _value(config, 'site.reservedCidrs')
    if reserved is not None:
        try:
            if not isinstance(reserved, list):
                raise ValueError
            networks = [ipaddress.ip_network(str(cidr)) for cidr in reserved]
            if any(a.version == b.version and a.overlaps(b)
                   for index, a in enumerate(networks) for b in networks[index + 1:]):
                raise ValueError
            if any(net.version == block.version and net.overlaps(block)
                   for net in networks for block in access_blocks):
                raise ValueError
        except ValueError:
            invalid.append('site.reservedCidrs (list of disjoint CIDRs, disjoint from site.accessNetwork)')
    upstream = _value(config, 'site.dockerUpstream')
    if upstream is not None and not str(upstream).startswith('https://'):
        invalid.append('site.dockerUpstream (https URL)')
    site = _value(config, 'site')
    if isinstance(site, dict):
        mirrors = site.get('registryMirrors', {})
        if not isinstance(mirrors, dict):
            invalid.append('site.registryMirrors (map of registry DNS hosts to ordered HTTPS origins)')
        else:
            for host, endpoints in mirrors.items():
                if not isinstance(host, str) or not HOSTNAME.fullmatch(host) or host == site.get('registry'):
                    invalid.append('site.registryMirrors (upstream DNS host must not be Harbor)')
                elif (not isinstance(endpoints, list) or not endpoints
                      or not all(_mirror_origin(url) and urlsplit(url).hostname not in (host, site.get('registry'))
                                 for url in endpoints) or len(set(endpoints)) != len(endpoints)):
                    invalid.append('site.registryMirrors.' + host + ' (ordered nonempty list of distinct HTTPS origins, not upstream or Harbor)')
        caches = site.get('harborProxyCache', {})
        if not isinstance(caches, dict) or any(host not in HARBOR_PROXY_UPSTREAMS or not isinstance(enabled, bool)
                                               for host, enabled in caches.items()):
            invalid.append('site.harborProxyCache (map of supported upstreams to booleans: ' + ', '.join(HARBOR_PROXY_UPSTREAMS) + ')')
        elif any(enabled and host == site.get('registry') for host, enabled in caches.items()):
            invalid.append('site.harborProxyCache (upstream must not be Harbor)')
    nodes = config.get('nodes') if isinstance(config, dict) else None
    if isinstance(nodes, list):
        for index, node in enumerate(nodes):
            prefix = 'nodes[%d].' % index
            for key in ('name', 'address', 'user', 'criEndpoint', 'roles'):
                if _value(node, key) is None:
                    missing.append(prefix + key)
            if not isinstance(node, dict):
                continue
            if node.get('name') and not NODE_NAME.match(str(node['name'])):
                invalid.append(prefix + 'name (Kubernetes node name)')
            if node.get('address') and not _ip(node['address']):
                invalid.append(prefix + 'address (IP address)')
            if node.get('criEndpoint') and not re.search(r'/(crio|containerd)\.sock$', str(node['criEndpoint'])):
                invalid.append(prefix + 'criEndpoint (crio.sock or containerd.sock)')
            roles = node.get('roles') or []
            if not isinstance(roles, list) or any(role not in ROLES for role in roles):
                invalid.append(prefix + 'roles (subset of ' + ', '.join(ROLES) + ')')
                continue
            if 'data-disk' in roles and not UUID.match(str(node.get('dataDiskUuid', ''))):
                (missing if 'dataDiskUuid' not in node else invalid).append(prefix + 'dataDiskUuid')
            if 'vfio-gpu' in roles:
                vfio = node.get('vfio') if isinstance(node.get('vfio'), dict) else {}
                if not PCI_ADDRESS.match(str(vfio.get('pciAddress', ''))):
                    (missing if 'pciAddress' not in vfio else invalid).append(prefix + 'vfio.pciAddress')
                if not isinstance(vfio.get('iommuGroup'), int):
                    (missing if 'iommuGroup' not in vfio else invalid).append(prefix + 'vfio.iommuGroup')
            if {'attached-network-central', 'gpu', 'vfio-gpu', 'data-disk'} & set(roles) and 'worker' not in roles:
                invalid.append(prefix + 'roles (gpu/vfio-gpu/data-disk/attached-network-central require worker)')
        roles = [role for node in nodes if isinstance(node, dict) and isinstance(node.get('roles'), list) for role in node['roles']]
        for role, low, high in (('control-plane', 1, 1), ('worker', 1, None), ('data-disk', 1, 1), ('attached-network-central', 1, 1), ('vfio-gpu', 0, 1)):
            count = roles.count(role)
            if count < low or (high is not None and count > high):
                invalid.append('nodes (%s role on %s node%s)' % (role, low if low == high else ('at least %d' % low if high is None else 'at most %d' % high), '' if high == 1 else 's'))
        for key in ('name', 'address'):
            values = [node.get(key) for node in nodes if isinstance(node, dict) and node.get(key)]
            if len(values) != len(set(values)):
                invalid.append('nodes (duplicate %s)' % key)
    elif nodes is not None:
        invalid.append('nodes (list)')
    if missing or invalid:
        raise SiteError('deployment-site file is incomplete: ' + '; '.join(
            (['missing: ' + ', '.join(missing)] if missing else []) + (['invalid: ' + ', '.join(invalid)] if invalid else [])))


class Site:
    def __init__(self, config):
        validate(config)
        site = config['site']
        self._site = site
        self.dns_zone = site['dnsZone']
        self.public_address = site['publicAddress']
        self.registry = site['registry']
        self.keycloak = site['keycloak']
        self.identity_url = 'https://' + self.keycloak
        self.node_cidrs = [str(cidr) for cidr in site['nodeCidrs']]
        self.reserved_cidrs = [str(ipaddress.ip_network(cidr)) for cidr in site.get('reservedCidrs') or []]
        self.egress_probe_url = site['egressProbeUrl']
        proxy = site.get('egressProxy')
        self.egress_proxy = (proxy['host'], proxy['port']) if proxy else None
        # Pull-through upstream of the Docker Hub mirror (Docker Hub itself when unset).
        self.docker_upstream = site.get('dockerUpstream', 'https://registry-1.docker.io')
        self.registry_mirrors = copy.deepcopy(site.get('registryMirrors', {}))
        self.harbor_proxy_projects = {host: 'harbor-proxy-' + host
                                      for host, enabled in site.get('harborProxyCache', {}).items() if enabled}
        self.gateway_vip = config['gatewayVip']
        self.nodes = config['nodes']

    def portal(self, stage):
        return self._site['stages'][stage]['portal']

    def portal_url(self, stage):
        return 'https://' + self.portal(stage)

    def s3(self, stage):
        return self._site['stages'][stage]['s3']

    def vpn(self, stage):
        return self._site['vpn'][stage]

    def access_network(self, stage):
        return str(self._site['accessNetwork'][stage])

    def issuer(self, stage):
        return self.identity_url + '/realms/lw-' + stage

    def keycloak_admin_base(self, stage):
        return self.identity_url + '/admin/realms/lw-' + stage + '/'

    def role(self, name):
        return [node for node in self.nodes if name in node['roles']]

    @property
    def workers(self):
        return self.role('worker')

    @property
    def local_node(self):
        """The control-plane node; bootstrap runs there, so its commands run without SSH."""
        return self.role('control-plane')[0]

    @property
    def data_disk_node(self):
        return self.role('data-disk')[0]

    @property
    def vfio_node(self):
        nodes = self.role('vfio-gpu')
        return nodes[0] if nodes else None

    @property
    def attached_central(self):
        return self.role('attached-network-central')[0]

    def node(self, address):
        for node in self.nodes:
            if node['address'] == address:
                return node
        raise SiteError('node ' + str(address) + ' is not in the deployment-site nodes: ' + ', '.join(n['address'] for n in self.nodes))

    @staticmethod
    def cri_service(node):
        return 'crio' if node['criEndpoint'].endswith('/crio.sock') else 'containerd'

    @staticmethod
    def is_local(node):
        return 'control-plane' in node['roles']

    def chart_values(self, stage):
        """Helm values for both charts; profiles hold only non-site settings."""
        return {'portalHostname': self.portal(stage),
                'issuer': self.issuer(stage), 'registryHost': self.registry, 'vpnHostname': self.vpn(stage),
                'minio': {'publicHostname': self.s3(stage), 'artifacts': dict(ARTIFACT_STORE)}}

    def stage_values(self, profile, stage):
        values = copy.deepcopy(profile)
        for key, value in self.chart_values(stage).items():
            if isinstance(value, dict):
                values.setdefault(key, {}).update(value)
            else:
                values[key] = value
        return values

    def identity_values(self, values):
        values = copy.deepcopy(values)
        values.setdefault('identity', {})['hostname'] = self.keycloak
        return values

    def public_hostnames(self):
        """Every public A record the shared ingress owns (DNS-01 + Gateway)."""
        return [*(self.portal(stage) for stage in STAGES), self.registry, self.keycloak,
                *(self.vpn(stage) for stage in STAGES)]

    def gateway_hosts(self):
        """Ordered TLS-passthrough listener name -> hostname for the shared Gateway."""
        hosts = {'portal-' + stage: self.portal(stage) for stage in STAGES}
        hosts.update({'harbor-tls': self.registry, 'keycloak-tls': self.keycloak})
        hosts.update({'vpn-' + stage: self.vpn(stage) for stage in STAGES})
        return hosts

    def export(self, stage):
        return {'registry': self.registry, 'portalUrl': self.portal_url(stage), 'issuer': self.issuer(stage),
                'chartValues': self.chart_values(stage), 'harborProxyProjects': self.harbor_proxy_projects,
                'vpn': self.vpn(stage), 'accessNetwork': self.access_network(stage)}


def load_config(path):
    """Read protected deployment inputs without exposing them in Site or its export."""
    path = Path(path)
    if not path.is_absolute() or path.is_symlink() or not path.is_file() or path.stat().st_mode & 0o077:
        raise SiteError('deployment-site file must be an absolute regular 0600 file')
    if path.resolve().is_relative_to(ROOT):
        raise SiteError('deployment-site file must be outside the repository')
    return yaml.safe_load(path.read_text())


def load_file(path):
    return Site(load_config(path))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('command', choices=('validate', 'export'))
    parser.add_argument('--config', required=True)
    parser.add_argument('--stage', choices=STAGES)
    args = parser.parse_args()
    try:
        site = load_file(args.config)
    except SiteError as error:
        print(error, file=sys.stderr)
        raise SystemExit(2)
    if args.command == 'export':
        if not args.stage:
            parser.error('export requires --stage')
        print(json.dumps(site.export(args.stage)))


if __name__ == '__main__':
    main()
