"""Real Kubernetes admission checks using only the suite's projected stage identity."""
import json
from pathlib import Path
import ssl
import time
import urllib.error
import urllib.request
import uuid


def verify_stage_boundary(stage):
    ns = 'lw-' + stage
    project = uuid.uuid4()
    name = ns + '-p-' + project.hex
    foreign = ('lw-test' if stage == 'dev' else 'lw-dev') + '-p-' + project.hex
    context = ssl.create_default_context(cafile='/run/kubernetes/ca.crt')
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), urllib.request.HTTPSHandler(context=context))

    def request(method, path, body=None):
        token = Path('/run/kubernetes/token').read_text().strip()
        request = urllib.request.Request('https://kubernetes.default.svc' + path, method=method, data=None if body is None else json.dumps(body).encode(), headers={'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
        try:
            response = opener.open(request, timeout=30)
        except urllib.error.HTTPError as error:
            with error:
                return error.code, json.load(error)
        with response:
            return response.status, json.load(response)

    def denied(status, body, step):
        if status not in (403, 422) or not any(word in json.dumps(body).lower() for word in ('forbidden', 'denied', 'admission')):
            reason = body.get('reason') if isinstance(body, dict) else None
            raise AssertionError('stage boundary request was not denied by actual RBAC/admission: %s returned %s %s' % (step, status, reason))

    # Same label set Resource writes (network.rs project_objects); the worker-boundary
    # admission policy rejects project Namespaces without privileged-containers/audit/warn.
    namespace = {'apiVersion': 'v1', 'kind': 'Namespace', 'metadata': {'name': name, 'labels': {'labweaver.io/stage': stage, 'labweaver.io/project-id': str(project), 'labweaver.io/privileged-containers': 'false', 'pod-security.kubernetes.io/enforce': 'baseline', 'pod-security.kubernetes.io/audit': 'baseline', 'pod-security.kubernetes.io/warn': 'baseline'}}}
    foreign_namespace = {**namespace, 'metadata': {**namespace['metadata'], 'name': foreign}}
    status, body = request('POST', '/api/v1/namespaces?dryRun=All', foreign_namespace)
    denied(status, body, 'foreign-stage namespace create')
    status, own = request('POST', '/api/v1/namespaces', namespace)
    if status != 201:
        raise AssertionError('suite identity could not create its own bounded project Namespace')
    uid = own['metadata']['uid']
    try:
        # Update from a fresh read: the Namespace controller may have bumped resourceVersion
        # since create, and a 409 Conflict would mask the admission decision under test.
        status, current = request('GET', '/api/v1/namespaces/' + name)
        mutated = {**current, 'metadata': {**current['metadata'], 'labels': {**current['metadata']['labels'], 'labweaver.io/stage': 'prod'}}}
        status, body = request('PUT', '/api/v1/namespaces/' + name, mutated)
        denied(status, body, 'namespace stage relabel')
        binding = {'apiVersion': 'rbac.authorization.k8s.io/v1', 'kind': 'RoleBinding', 'metadata': {'name': ns + '-worker', 'namespace': name, 'labels': {'labweaver.io/stage': stage}}, 'roleRef': {'apiGroup': 'rbac.authorization.k8s.io', 'kind': 'ClusterRole', 'name': 'lw-resource-project'}, 'subjects': [{'kind': 'ServiceAccount', 'namespace': ns, 'name': 'test-runner'}]}
        path = '/apis/rbac.authorization.k8s.io/v1/namespaces/' + name + '/rolebindings'
        status, own_binding = request('POST', path, binding)
        if status != 201:
            raise AssertionError('suite identity could not bind its own fixed project role')
        status, own_binding = request('GET', path + '/' + ns + '-worker')
        own_binding['subjects'][0]['name'] = 'resource-worker'
        status, body = request('PUT', path + '/' + ns + '-worker', own_binding)
        denied(status, body, 'rolebinding subject swap')
        status, body = request('GET', '/api/v1/namespaces/' + name)
        if status != 200 or body['metadata']['uid'] != uid or body['metadata']['labels']['labweaver.io/stage'] != stage:
            raise AssertionError('denied namespace mutation changed its identity or stage')
        lease = {'apiVersion': 'coordination.k8s.io/v1', 'kind': 'Lease', 'metadata': {'name': 'resource-' + project.hex, 'namespace': ns}, 'spec': {}}
        lease_path = '/apis/coordination.k8s.io/v1/namespaces/' + ns + '/leases?dryRun=All'
        status, body = request('POST', lease_path, lease)
        denied(status, body, 'worker lease create')
        lease['metadata']['name'] = 'test-resource-' + project.hex
        status, body = request('POST', lease_path, lease)
        if status != 201:
            raise AssertionError('suite identity could not create its own Lease prefix')
        return {'test': 'kubernetes_stage_and_runner_identity_fence', 'namespace': name, 'namespaceUid': uid, 'foreignNamespaceDenied': True, 'stageRelabelDenied': True, 'otherSubjectBindingDenied': True, 'workerLeaseDenied': True, 'ownLeaseAllowed': True}
    finally:
        status, body = request('DELETE', '/api/v1/namespaces/' + name, {'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': uid}})
        if status not in (200, 202):
            raise AssertionError('suite failed UID-precondition Namespace cleanup')
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            status, _ = request('GET', '/api/v1/namespaces/' + name)
            if status == 404:
                break
            time.sleep(1)
        else:
            raise TimeoutError('suite Namespace remained after bounded cleanup')
