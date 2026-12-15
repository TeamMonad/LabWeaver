"""Platform infrastructure and stage-specific policies reconciled by cluster-bootstrap.py."""
import base64
import ipaddress
import json
import re

import yaml

USER_RUNTIME = {'labweaver.io/user-runtime': 'true'}
GPU_PRODUCT_LABEL = 'nvidia.com/gpu.product'
GPU_PRODUCT_VALUE = re.compile(r'^[A-Za-z0-9]([-A-Za-z0-9_.]*[A-Za-z0-9])?$')
NFS_MOUNT_OPTIONS = ['nfsvers=4.2', 'hard', 'timeo=600', 'retrans=2']
CLUSTER_NO_PROXY = '10.0.0.0/8,10.96.0.0/12,.svc,.cluster.local,127.0.0.1,localhost'
MONITORING = {'release': 'monitoring'}


def runtimeclasses(apply):
    """The three V0 RuntimeClasses."""
    for name, handler, selector in (
        ('labweaver-user', 'labweaver-user', USER_RUNTIME),
        ('labweaver-privileged', 'labweaver-privileged', USER_RUNTIME),
        ('labweaver-task', 'labweaver-task', {'labweaver.io/runsc-verified': 'true'}),
    ):
        apply({'apiVersion': 'node.k8s.io/v1', 'kind': 'RuntimeClass', 'metadata': {'name': name}, 'handler': handler, 'scheduling': {'nodeSelector': selector}})


def gpu_product_label(products):
    """Map observed host GPU product names to one Kubernetes label value, or reject."""
    if not isinstance(products, list):
        raise ValueError('worker probe facts gpuProducts must be a list')
    if not products:
        raise ValueError('verified GPU worker must report GPU products')
    if any(not isinstance(product, str) for product in products):
        raise ValueError('worker probe facts gpuProducts must contain strings')
    if len(set(products)) != 1:
        raise ValueError('GPU worker reports mixed products: ' + ', '.join(sorted(set(products))))
    product = products[0]
    if not product or product.lower() == 'unknown':
        raise ValueError('GPU product must not be empty or unknown')
    if product != product.strip() or any(char.isspace() and char != ' ' for char in product):
        raise ValueError('GPU product has invalid whitespace: ' + repr(product))
    value = product.replace(' ', '-')
    if len(value) > 63 or not GPU_PRODUCT_VALUE.fullmatch(value):
        raise ValueError('GPU product is not a valid Kubernetes label value: ' + repr(product))
    return value


def node_labels(kubectl, receipt, facts):
    """Reconcile bootstrap-owned worker labels from per-node probe facts (UID + resourceVersion fenced)."""
    retained = {o['uid'] for o in receipt['retainedObjects'] if o['kind'] == 'Node'}
    nodes = json.loads(kubectl('get', 'nodes', '-o', 'json'))['items']
    applied = []
    pending = []
    for fact in facts:
        if not isinstance(fact.get('gpu'), bool) or not isinstance(fact.get('egressDirect'), bool):
            raise ValueError('worker probe facts must carry boolean gpu/egressDirect')
        products = fact.get('gpuProducts', [])
        if not isinstance(products, list):
            raise ValueError('worker probe facts gpuProducts must be a list')
        product = None
        if fact['gpu']:
            product = gpu_product_label(products)
        elif products:
            raise ValueError('non-GPU worker must not report GPU products')
        node = [n for n in nodes if any(a['address'] == fact['address'] for a in n['status']['addresses'])]
        if len(node) != 1 or node[0]['metadata']['uid'] not in retained:
            raise ValueError('worker node for ' + fact['address'] + ' is missing or not in the retained UID inventory')
        meta = node[0]['metadata']
        labels = dict(meta.get('labels', {}))
        labels.update({'labweaver.io/worker': 'true', 'labweaver.io/runsc-verified': 'true', 'labweaver.io/user-runtime': 'true'})
        for key, present in (('labweaver.io/gpu-node', fact['gpu']), ('labweaver.io/egress-direct', fact['egressDirect'])):
            if present:
                labels[key] = 'true'
            else:
                labels.pop(key, None)
        labels.setdefault('labweaver.io/node-group', 'general')
        if product is not None:
            if GPU_PRODUCT_LABEL in labels:
                if labels[GPU_PRODUCT_LABEL] != product:
                    raise ValueError(meta['name'] + ' existing ' + GPU_PRODUCT_LABEL + ' ' + repr(labels[GPU_PRODUCT_LABEL]) + ' conflicts with observed product ' + product)
            else:
                labels[GPU_PRODUCT_LABEL] = product
        if labels != meta.get('labels', {}):
            pending.append((meta, labels))
        applied.append({'node': meta['name'], 'uid': meta['uid'], 'gpuNode': fact['gpu'], 'egressDirect': fact['egressDirect']})
    for meta, labels in pending:
        patch = [{'op': 'test', 'path': '/metadata/uid', 'value': meta['uid']}, {'op': 'test', 'path': '/metadata/resourceVersion', 'value': meta['resourceVersion']}, {'op': 'replace', 'path': '/metadata/labels', 'value': labels}]
        kubectl('patch', 'node', meta['name'], '--type=json', '-p', json.dumps(patch))
    return applied


def data_disk(apply, site, get, kubectl):
    node = site.data_disk_node
    # The CSI driver creates each volume directory root-owned 0755 and NFS ignores fsGroup,
    # so non-root writers (CDI importer uid 107, user-namespace Pods) got EACCES on the
    # volume root. mountPermissions makes the driver chmod the per-volume directory.
    parameters = {'server': node['address'], 'share': '/var/lib/labweaver/data/nfs', 'mountPermissions': '0777'}
    existing = get('storageclass', 'lw-nfs-data')
    if existing and existing.get('parameters') != parameters:
        # StorageClass parameters are immutable. Replacing the class leaves bound PVs untouched.
        body = json.dumps({'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': existing['metadata']['uid']}})
        kubectl('delete', '--raw=/apis/storage.k8s.io/v1/storageclasses/lw-nfs-data', '-f', '-', data=body.encode())
    apply({'apiVersion': 'storage.k8s.io/v1', 'kind': 'StorageClass', 'metadata': {'name': 'lw-nfs-data'}, 'provisioner': 'nfs.csi.k8s.io', 'parameters': parameters, 'mountOptions': NFS_MOUNT_OPTIONS, 'reclaimPolicy': 'Delete', 'allowVolumeExpansion': True, 'volumeBindingMode': 'Immediate'})
    disk = 'instance="' + node['address'] + ':9100",mountpoint="/var/lib/labweaver/data"'
    ratio = 'node_filesystem_avail_bytes{' + disk + '} / node_filesystem_size_bytes{' + disk + '}'
    apply({'apiVersion': 'monitoring.coreos.com/v1', 'kind': 'PrometheusRule', 'metadata': {'name': 'lw-data-disk', 'namespace': 'lw-monitoring', 'labels': MONITORING}, 'spec': {'groups': [{'name': 'lw-data-disk', 'rules': [
        {'alert': 'LabWeaverDataDiskLow', 'expr': ratio + ' < 0.15', 'for': '10m', 'labels': {'severity': 'warning'}, 'annotations': {'summary': node['name'] + ' /var/lib/labweaver/data has less than 15% free space'}},
        {'alert': 'LabWeaverDataDiskCritical', 'expr': ratio + ' < 0.05', 'for': '5m', 'labels': {'severity': 'critical'}, 'annotations': {'summary': node['name'] + ' /var/lib/labweaver/data has less than 5% free space'}},
    ]}]}})


def rawfile(lock, private, download, run, save, namespace, helm, apply, site):
    spec = lock['platform_foundation']['openebs']
    chart = download(spec['chart_url'], spec['chart_sha256'], 'openebs.tgz')
    pins = spec['images']

    def tag(reference):
        return reference.rsplit(':', 1)[1] + '@' + pins[reference]
    sidecar = 'registry.k8s.io/sig-storage/'
    values = {
        'engines': {'local': {'lvm': {'enabled': False}, 'zfs': {'enabled': False}, 'rawfile': {'enabled': True}, 'hostpath': {'enabled': False}}, 'replicated': {'mayastor': {'enabled': False}}},
        'loki': {'enabled': False}, 'alloy': {'enabled': False}, 'preUpgradeHook': {'enabled': False},
        'openebs-crds': {'csi': {'volumeSnapshots': {'enabled': False, 'keep': False}}},
        'rawfile-localpv': {
            'analytics': {'enabled': False},
            'crds': {'enabled': False, 'csi': {'volumeSnapshots': {'enabled': False}}},
            'capabilities': {'snapshots': {'enabled': False}},
            'snapshotClasses': [], 'storageClasses': [],
            'image': {'registry': 'docker.io', 'repository': 'openebs/rawfile-localpv', 'tag': tag('docker.io/openebs/rawfile-localpv:v0.15.3')},
            'controller': {'nodeSelector': USER_RUNTIME, 'externalResizer': {'image': {'tag': tag(sidecar + 'csi-resizer:v2.2.1')}}},
            'node': {
                'nodeSelector': USER_RUNTIME,
                'driverRegistrar': {'image': {'tag': tag(sidecar + 'csi-node-driver-registrar:v2.17.0')}},
                'externalProvisioner': {'image': {'tag': tag(sidecar + 'csi-provisioner:v6.3.0')}},
                'storagePools': {'default': {'path': '/var/lib/labweaver/rawfile/', 'reservedCapacity': '30%', 'reservedCapacityMode': 'plain'}},
            },
            'metrics': {'enabled': True, 'serviceMonitor': {'enabled': False}},
        },
    }
    # Refuse any rendered object other than the Rawfile engine or any unpinned image.
    path = private / 'openebs-render-values.json'
    save(path, values)
    rendered = [o for o in yaml.safe_load_all(run(['helm', 'template', 'openebs', str(chart), '--namespace', 'openebs', '--values', str(path), '--include-crds'])) if o]
    allowed = {'ServiceAccount', 'Secret', 'ClusterRole', 'ClusterRoleBinding', 'Service', 'DaemonSet', 'Deployment', 'CSIDriver'}
    for obj in rendered:
        if obj['kind'] not in allowed or (obj['kind'] != 'CSIDriver' and 'rawfile-localpv' not in obj['metadata']['name']):
            raise ValueError('STOP: OpenEBS rendered a non-Rawfile object ' + obj['kind'] + '/' + obj['metadata']['name'])
        if obj['kind'] in ('DaemonSet', 'Deployment'):
            pod = obj['spec']['template']['spec']
            for container in pod.get('initContainers', []) + pod['containers']:
                reference, _, digest = container['image'].partition('@')
                if pins.get(reference) != digest:
                    raise ValueError('OpenEBS image is not pinned by versions.lock.yml: ' + container['image'])
    namespace('openebs', enforce='privileged')
    helm('openebs', chart, 'openebs', values)
    apply({'apiVersion': 'storage.k8s.io/v1', 'kind': 'StorageClass', 'metadata': {'name': 'lw-rawfile'}, 'provisioner': 'rawfile.csi.openebs.io', 'volumeBindingMode': 'WaitForFirstConsumer', 'allowVolumeExpansion': True, 'reclaimPolicy': 'Delete', 'parameters': {'csi.storage.k8s.io/fstype': 'ext4', 'thinProvision': 'true', 'formatOptions': '-m 0'}})
    apply({'apiVersion': 'monitoring.coreos.com/v1', 'kind': 'ServiceMonitor', 'metadata': {'name': 'rawfile-localpv-node', 'namespace': 'openebs', 'labels': MONITORING}, 'spec': {'namespaceSelector': {'matchNames': ['openebs']}, 'selector': {'matchLabels': {'app.kubernetes.io/instance': 'openebs', 'app.kubernetes.io/name': 'rawfile-localpv', 'component': 'node'}}, 'endpoints': [{'port': 'metrics', 'path': '/metrics', 'interval': '1m'}]}})
    node = site.data_disk_node
    root = 'instance="' + node['address'] + ':9100",mountpoint="/"'
    apply({'apiVersion': 'monitoring.coreos.com/v1', 'kind': 'PrometheusRule', 'metadata': {'name': 'lw-rawfile', 'namespace': 'lw-monitoring', 'labels': MONITORING}, 'spec': {'groups': [{'name': 'lw-rawfile', 'rules': [
        {'alert': 'LabWeaverRawfilePoolLow', 'expr': 'rawfile_pool_remaining_capacity_bytes < 21474836480', 'for': '10m', 'labels': {'severity': 'warning'}, 'annotations': {'summary': 'Rawfile pool has less than 20 GiB remaining'}},
        {'alert': 'LabWeaverRawfilePoolCritical', 'expr': 'rawfile_pool_remaining_capacity_bytes < 10737418240', 'for': '5m', 'labels': {'severity': 'critical'}, 'annotations': {'summary': 'Rawfile pool has less than 10 GiB remaining'}},
        {'alert': 'LabWeaverDataNodeRootDiskLow', 'expr': 'node_filesystem_avail_bytes{' + root + '} / node_filesystem_size_bytes{' + root + '} < 0.15', 'for': '10m', 'labels': {'severity': 'critical'}, 'annotations': {'summary': node['name'] + ' root filesystem has less than 15% free space'}},
    ]}]}})


def docker_mirror(lock, apply, kubectl, site):
    image = lock['platform_foundation']['docker_mirror']
    ns = 'lw-registry'
    labels = {'app.kubernetes.io/name': 'docker-mirror'}
    # Upstream fetches go through the site's egress proxy when one is declared, else direct HTTPS.
    if site.egress_proxy:
        proxy_host, proxy_port = site.egress_proxy
        proxy = 'http://' + proxy_host + ':' + str(proxy_port)
        env = [{'name': key, 'value': proxy} for key in ('HTTPS_PROXY', 'HTTP_PROXY', 'https_proxy', 'http_proxy')]
        env += [{'name': key, 'value': CLUSTER_NO_PROXY} for key in ('NO_PROXY', 'no_proxy')]
        upstream = {'toCIDR': [proxy_host + '/32'], 'toPorts': [{'ports': [{'port': str(proxy_port), 'protocol': 'TCP'}]}]}
    else:
        env = []
        upstream = {'toEntities': ['world'], 'toPorts': [{'ports': [{'port': '443', 'protocol': 'TCP'}]}]}
    config = {'version': 0.1, 'log': {'level': 'info'}, 'storage': {'filesystem': {'rootdirectory': '/var/lib/registry'}, 'delete': {'enabled': True}}, 'http': {'addr': ':5000'}, 'proxy': {'remoteurl': site.docker_upstream, 'ttl': '168h'}}
    apply({'apiVersion': 'v1', 'kind': 'ConfigMap', 'metadata': {'name': 'docker-mirror', 'namespace': ns}, 'data': {'config.yml': yaml.safe_dump(config, sort_keys=True)}})
    apply({'apiVersion': 'v1', 'kind': 'PersistentVolumeClaim', 'metadata': {'name': 'docker-mirror', 'namespace': ns}, 'spec': {'accessModes': ['ReadWriteOnce'], 'storageClassName': 'lw-nfs-data', 'resources': {'requests': {'storage': '100Gi'}}}})
    apply({'apiVersion': 'apps/v1', 'kind': 'Deployment', 'metadata': {'name': 'docker-mirror', 'namespace': ns, 'labels': labels}, 'spec': {
        'replicas': 1, 'strategy': {'type': 'Recreate'}, 'selector': {'matchLabels': labels},
        'template': {'metadata': {'labels': labels, 'annotations': {'labweaver.io/config-sha256': __import__('hashlib').sha256(yaml.safe_dump(config, sort_keys=True).encode()).hexdigest()}}, 'spec': {
            'automountServiceAccountToken': False, 'enableServiceLinks': False, 'nodeSelector': USER_RUNTIME,
            'securityContext': {'seccompProfile': {'type': 'RuntimeDefault'}},
            'containers': [{'name': 'registry', 'image': image, 'env': env, 'ports': [{'name': 'http', 'containerPort': 5000}],
                            'securityContext': {'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True, 'capabilities': {'drop': ['ALL']}},
                            'readinessProbe': {'httpGet': {'path': '/v2/', 'port': 5000}, 'periodSeconds': 10},
                            'livenessProbe': {'tcpSocket': {'port': 5000}, 'periodSeconds': 20},
                            'resources': {'requests': {'cpu': '100m', 'memory': '256Mi'}, 'limits': {'cpu': '1', 'memory': '1Gi'}},
                            'volumeMounts': [{'name': 'config', 'mountPath': '/etc/distribution', 'readOnly': True}, {'name': 'data', 'mountPath': '/var/lib/registry'}, {'name': 'tmp', 'mountPath': '/tmp'}]}],
            'volumes': [{'name': 'config', 'configMap': {'name': 'docker-mirror'}}, {'name': 'data', 'persistentVolumeClaim': {'claimName': 'docker-mirror'}}, {'name': 'tmp', 'emptyDir': {}}]}}}})
    apply({'apiVersion': 'v1', 'kind': 'Service', 'metadata': {'name': 'docker-mirror', 'namespace': ns, 'labels': labels}, 'spec': {'selector': labels, 'ports': [{'name': 'http', 'port': 5000, 'targetPort': 5000, 'protocol': 'TCP'}]}})
    apply({'apiVersion': 'cilium.io/v2', 'kind': 'CiliumNetworkPolicy', 'metadata': {'name': 'docker-mirror', 'namespace': ns}, 'spec': {
        'endpointSelector': {'matchLabels': labels},
        'ingress': [{'fromEndpoints': [{'matchExpressions': [
            {'key': 'k8s:io.cilium.k8s.namespace.labels.labweaver.io/project-id', 'operator': 'Exists'},
            {'key': 'labweaver.io/docker-mode', 'operator': 'In', 'values': ['rootless', 'privileged']}]}],
            'toPorts': [{'ports': [{'port': '5000', 'protocol': 'TCP'}]}]}],
        'egress': [
            {'toEndpoints': [{'matchLabels': {'k8s:io.kubernetes.pod.namespace': 'kube-system', 'k8s-app': 'kube-dns'}}], 'toPorts': [{'ports': [{'port': '53', 'protocol': 'UDP'}, {'port': '53', 'protocol': 'TCP'}]}]},
            upstream]}})
    kubectl('-n', ns, 'rollout', 'status', 'deployment/docker-mirror', '--timeout=10m')


def virtiofs_admission(apply, get, stage, control_plane):
    """Limit the stateless virtiofs UID adapter to KubeVirt launcher creation in this stage."""
    ns = 'lw-' + stage
    controller = get('deployment', 'virt-controller', 'kubevirt')['spec']['template']['spec']['serviceAccountName']
    ca = get('configmap', 'stage-ca', ns)['data']['ca.crt']
    # In tunnel mode an API-server connection arrives from the control-plane
    # Cilium router, not the node IP or the reserved kube-apiserver identity.
    addresses = get('ciliumnode', control_plane)['spec']['addresses']
    sources = [str(ipaddress.ip_network(ipaddress.ip_address(a['ip'])))
               for a in addresses if a['type'] == 'CiliumInternalIP']
    if not sources:
        raise ValueError('missing control-plane Cilium router address for virtiofs admission')
    port = 9443
    apply({'apiVersion': 'cilium.io/v2', 'kind': 'CiliumNetworkPolicy',
           'metadata': {'namespace': ns, 'name': 'virtiofs-admission'},
           'spec': {'endpointSelector': {'matchLabels': {'app': 'resource-service'}},
                    'ingress': [{'fromCIDR': sources, 'toPorts': [{'ports': [{'port': str(port), 'protocol': 'TCP'}]}]}]}})
    name = ns + '-virtiofs'
    apply({'apiVersion': 'admissionregistration.k8s.io/v1', 'kind': 'MutatingWebhookConfiguration',
           'metadata': {'name': name, 'labels': {'labweaver.io/stage': stage}},
           'webhooks': [{
               'name': name + '.labweaver.io', 'sideEffects': 'None', 'failurePolicy': 'Fail',
               'timeoutSeconds': 5, 'admissionReviewVersions': ['v1'],
               'clientConfig': {'caBundle': base64.b64encode(ca.encode()).decode(),
                                'service': {'namespace': ns, 'name': 'resource-service',
                                            'path': '/admission/virtiofs', 'port': port}},
               'rules': [{'apiGroups': [''], 'apiVersions': ['v1'], 'operations': ['CREATE'],
                          'resources': ['pods'], 'scope': 'Namespaced'}],
               'namespaceSelector': {'matchLabels': {'labweaver.io/stage': stage},
                                     'matchExpressions': [{'key': 'labweaver.io/project-id', 'operator': 'Exists'}]},
               'objectSelector': {'matchLabels': {'kubevirt.io': 'virt-launcher', 'labweaver.io/stage': stage}},
               'matchConditions': [
                   {'name': 'controller', 'expression': f"request.userInfo.username == 'system:serviceaccount:kubevirt:{controller}'"},
                   {'name': 'shared-directory', 'expression': "object.spec.containers.exists(c, c.name.startsWith('virtiofs-share-'))"},
               ],
           }]})


def images_namespace(apply, stage):
    """Bootstrap-owned image import namespace (plan M3.7); Resource Jobs/CDI run here."""
    ns = 'lw-' + stage + '-images'
    apply({'apiVersion': 'v1', 'kind': 'Namespace', 'metadata': {'name': ns, 'labels': {'app.kubernetes.io/part-of': 'labweaver-infrastructure', 'labweaver.io/stage': stage, 'pod-security.kubernetes.io/enforce': 'baseline', 'pod-security.kubernetes.io/warn': 'baseline', 'pod-security.kubernetes.io/audit': 'baseline'}}})
    apply({'apiVersion': 'rbac.authorization.k8s.io/v1', 'kind': 'RoleBinding', 'metadata': {'name': 'lw-' + stage + '-worker', 'namespace': ns, 'labels': {'labweaver.io/stage': stage}}, 'roleRef': {'apiGroup': 'rbac.authorization.k8s.io', 'kind': 'ClusterRole', 'name': 'lw-resource-project'}, 'subjects': [{'kind': 'ServiceAccount', 'namespace': 'lw-' + stage, 'name': 'resource-worker'}]})
    # Egress only: DNS, the stage object store that issues staging GET/PUT URLs
    # (the only platform endpoint import Jobs and CDI importers use), and lxc images.
    apply({'apiVersion': 'cilium.io/v2', 'kind': 'CiliumNetworkPolicy', 'metadata': {'name': 'image-imports', 'namespace': ns}, 'spec': {
        'endpointSelector': {},
        'egress': [
            {'toEndpoints': [{'matchLabels': {'k8s:io.kubernetes.pod.namespace': 'kube-system', 'k8s-app': 'kube-dns'}}], 'toPorts': [{'ports': [{'port': '53', 'protocol': 'UDP'}, {'port': '53', 'protocol': 'TCP'}], 'rules': {'dns': [{'matchPattern': '*'}]}}]},
            {'toEndpoints': [{'matchLabels': {'k8s:io.kubernetes.pod.namespace': 'lw-' + stage, 'app': 'minio'}}], 'toPorts': [{'ports': [{'port': '9000', 'protocol': 'TCP'}]}]},
            # CDI host-assisted clone of a catalog disk into a VM: its clone-source Pod here
            # streams to the cdi-upload-server Pod CDI creates here for the temporary target.
            {'toEndpoints': [{'matchLabels': {'k8s:io.kubernetes.pod.namespace': ns, 'cdi.kubevirt.io': 'cdi-upload-server'}}], 'toPorts': [{'ports': [{'port': '8443', 'protocol': 'TCP'}]}]},
            # images.linuxcontainers.org answers file downloads with a redirect to a regional
            # mirror (e.g. sgp1mirror01.do.images.linuxcontainers.org). A Cilium matchPattern
            # '*' matches within one DNS label, so name the one- and two-label mirror forms.
            {'toFQDNs': [{'matchName': 'images.linuxcontainers.org'}, {'matchPattern': '*.images.linuxcontainers.org'}, {'matchPattern': '*.*.images.linuxcontainers.org'}], 'toPorts': [{'ports': [{'port': '443', 'protocol': 'TCP'}]}]}]}})
    # NetworkPolicies are additive and selecting MinIO isolates it, so this policy is
    # self-contained (a stage may not yet have the chart's stage-services default-deny):
    # the stage namespace and lw-ingress as before, plus the image namespace and this
    # stage's Resource-created project namespaces (task-io presigned input/output) on S3 only.
    apply({'apiVersion': 'networking.k8s.io/v1', 'kind': 'NetworkPolicy', 'metadata': {'name': 'image-imports-to-minio', 'namespace': 'lw-' + stage}, 'spec': {
        'podSelector': {'matchLabels': {'app': 'minio'}}, 'policyTypes': ['Ingress'],
        'ingress': [{'from': [{'podSelector': {}}]},
                    {'from': [{'namespaceSelector': {'matchLabels': {'kubernetes.io/metadata.name': 'lw-ingress'}}}]},
                    {'from': [{'namespaceSelector': {'matchLabels': {'kubernetes.io/metadata.name': ns}}}], 'ports': [{'port': 9000, 'protocol': 'TCP'}]},
                    {'from': [{'namespaceSelector': {'matchLabels': {'labweaver.io/stage': stage}, 'matchExpressions': [{'key': 'labweaver.io/project-id', 'operator': 'Exists'}]}}], 'ports': [{'port': 9000, 'protocol': 'TCP'}]}]}})
