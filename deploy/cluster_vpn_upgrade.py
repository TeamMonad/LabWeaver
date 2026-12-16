"""Narrow VPN admission and Headscale backup image transitions.

vpn-inspect emits a non-secret plan, not permission. Review it, set approved
true in a protected copy and pass that file to vpn-upgrade. The two actions
never update a controller, schedule, binding or Secret. Re-inspect after any
conflict. Normal vpn bootstrap owns the workload rollout, including removal
of old sidecar pins after the last corresponding Pod has gone away.
"""
from datetime import datetime, timezone
import copy
import hashlib
import json
import re
import time

import cluster_backup as backup
import cluster_tailnet as tailnet

ACTIONS = ('vpn-inspect', 'vpn-upgrade')
VAP = 'ValidatingAdmissionPolicy'
BINDING = 'ValidatingAdmissionPolicyBinding'
BACKUP = 'headscale-backup'
MANAGER = 'lw-v3-bootstrap'
LEGACY = 'kubectl-patch'
STAGE = 'labweaver.io/stage'
LABEL = 'labweaver.io/backup'
MESSAGE = 'VPN Pods must use the pinned images authorized for their workload.'
OLD_MESSAGE = 'VPN namespace Pods may only run the pinned Headscale and Tailscale images.'
# Previously approved upstream image, recognized only as historical input.
UPSTREAM = 'docker.io/restic/restic:0.19.1@sha256:136600b6ff6843d61d355f7f71f460a166429f35de6fd11b568fece3c9a4d510'
POD_PATH = '/spec/jobTemplate/spec/template/spec/'
CONTAINERS = (('containers', 'restic'), ('initContainers', 'sqlite-backup'))


def require(condition, reason):
    if not condition:
        raise ValueError('VPN upgrade: ' + reason)


class CommandFailure(RuntimeError):
    """Subprocess failure with explicit safe fields and protected diagnostics."""

    def __init__(self, program, returncode, diagnostic, *, admission_denials=()):
        self.program = program
        self.returncode = returncode
        self.diagnostic = diagnostic
        self.admission_denials = tuple(admission_denials)
        super().__init__('bootstrap subprocess failed: ' + program + '; protected diagnostics: ' + diagnostic)


# Kubernetes apiserver wraps policy denials as:
# ValidatingAdmissionPolicy '<policy>' with binding '<binding>' denied request: <message>
# The enclosing kubectl error may say "invalid" or "Forbidden"; only the
# structured policy fields are retained, never raw stdout/stderr.
ADMISSION_DENIAL = re.compile(
    r"ValidatingAdmissionPolicy\s+['\"]?(?P<policy>[^'\"\s]+)['\"]?\s+"
    r"with binding\s+['\"]?(?P<binding>[^'\"\s]+)['\"]?\s+"
    r"denied request:\s*(?P<message>[^\r\n]*)")


def parse_admission_denials(text):
    if not isinstance(text, str) or not text:
        return ()
    return tuple({'policy': match.group('policy'), 'binding': match.group('binding'),
                  'message': match.group('message')}
                 for match in ADMISSION_DENIAL.finditer(text))


def objects(stage, expression):
    require(stage in ('dev', 'test', 'prod'), 'invalid stage')
    ns = 'lw-' + stage + '-vpn'
    labels = {'app.kubernetes.io/part-of': 'labweaver-infrastructure', STAGE: stage}
    base = {'apiVersion': 'admissionregistration.k8s.io/v1', 'metadata': {'name': ns + '-pods', 'labels': labels}}
    policy = {**base, 'kind': VAP, 'spec': {
        'failurePolicy': 'Fail',
        'matchConstraints': {'resourceRules': [{'apiGroups': [''], 'apiVersions': ['v1'],
                                               'operations': ['CREATE', 'UPDATE'], 'resources': ['pods']}]},
        'variables': [{'name': 'containers', 'expression': 'object.spec.containers + (has(object.spec.initContainers) ? object.spec.initContainers : [])'}],
        'validations': [{'expression': expression, 'message': MESSAGE}],
    }}
    binding = {**copy.deepcopy(base), 'kind': BINDING, 'spec': {
        'policyName': ns + '-pods', 'validationActions': ['Deny'],
        'matchResources': {'namespaceSelector': {'matchExpressions': [
            {'key': 'kubernetes.io/metadata.name', 'operator': 'In', 'values': [ns]}]}},
    }}
    return policy, binding


def validate_ownership(obj, expected):
    meta, target = obj['metadata'], expected['metadata']
    require(obj['kind'] == expected['kind'] and obj['apiVersion'] == expected['apiVersion']
            and meta['name'] == target['name'] and meta.get('namespace') == target.get('namespace')
            and target['labels'].items() <= meta.get('labels', {}).items() and not meta.get('deletionTimestamp')
            and meta.get('uid') and meta.get('resourceVersion'), 'wrong stage, object, ownership labels or lifecycle')


def validate_policy(obj, expected):
    validate_ownership(obj, expected)
    # Accept only API defaults, not additional selectors, exclusions, variables,
    # matchConditions or alternate binding actions.
    spec = copy.deepcopy(obj['spec'])
    if obj['kind'] == VAP:
        require(len(spec['validations']) == 1, 'unexpected validation count')
        spec['validations'] = expected['spec']['validations']
        constraints = spec['matchConstraints']
    else:
        constraints = spec['matchResources']
    if constraints.get('matchPolicy') == 'Equivalent':
        constraints.pop('matchPolicy')
    for field in ('namespaceSelector', 'objectSelector'):
        if constraints.get(field) == {}:
            constraints.pop(field)
    for rule in constraints.get('resourceRules', []):
        if rule.get('scope') == '*':
            rule.pop('scope')
    require(spec == expected['spec'], 'admission policy or binding drift outside validations')


def cron_pair(cron, desired):
    validate_ownership(cron, desired)
    spec = cron['spec']
    template = spec['jobTemplate']['spec']['template']
    labels = desired['spec']['jobTemplate']['spec']['template']['metadata']['labels']
    require(spec['schedule'] == '53 3 * * *' and spec['concurrencyPolicy'] == 'Forbid'
            and not spec.get('suspend') and spec.get('timeZone', 'Etc/UTC') in ('UTC', 'Etc/UTC')
            and labels.items() <= template['metadata'].get('labels', {}).items(), 'unexpected backup schedule or labels')
    pod = template['spec']
    for field, name in CONTAINERS:
        require([c['name'] for c in pod[field]] == [name], 'unexpected backup container layout')
    return tuple(pod[field][0]['image'] for field, _ in CONTAINERS)


def trusted_pair(pair, registry, pins):
    restic, sqlite = pair
    locked = pins['restic']
    untagged = re.sub(r':[^/:@]+@sha256:', '@sha256:', locked)
    require(restic in (locked, untagged, UPSTREAM), 'unknown historical restic digest')
    if sqlite != pins['pi_base']:
        tailnet.trusted_image(registry, 'migration', sqlite)
    return pair


def legacy_expression(base, old, sidecars):
    return (tailnet.ordinary_fence(base, sidecars) + ' || '
            "(has(object.metadata.labels) && 'labweaver.io/backup' in object.metadata.labels && "
            "object.metadata.labels['labweaver.io/backup'] == 'true' && "
            'variables.containers.all(c, c.image in ' + json.dumps([*base, *old]) + '))')


def recognize(policy, stage, registry, pins, current):
    """Extract candidate pins, then re-render and compare the *whole* CEL.
    No acceptance by substring, and no splicing arbitrary CEL into a policy.
    """
    base = [pins['headscale'], pins['tailscale']]
    validation, = policy['spec']['validations']
    text = validation['expression']
    require(set(validation) == {'expression', 'message'} and validation['message'] in (OLD_MESSAGE, MESSAGE),
            'unknown VAP validation metadata')
    sides = {}
    for mode, component in tailnet.COMPONENTS.items():
        prefix = re.escape(registry + '/labweaver/' + component)
        values = set(re.findall(r'c\.image == "(' + prefix + r'@sha256:[a-f0-9]{64})"', text))
        require(len(values) <= 2, 'too many historical sidecar versions')
        if values:
            sides[mode] = values
    pairs = {trusted_pair(pair, registry, pins) for pair in re.findall(
        r'object\.spec\.containers\[0\]\.image == "([^"\s]+)" && object\.spec\.initContainers\[0\]\.image == "([^"\s]+)"', text)}
    if pairs:
        require(len(pairs) <= 2 and current in pairs
                and text == tailnet.image_fence(stage, base, pairs, sides), 'unexpected VPN transition policy')
        return sides, pairs, False
    require(not sides or (set(sides) == set(tailnet.COMPONENTS) and all(len(v) == 1 for v in sides.values())),
            'unknown legacy sidecar policy')
    restic, sqlite = current
    # The manually patched fence included both upstream pins and the active
    # untagged Harbor pair, in this exact order, including after the first
    # sidecar-only rollout. Neither upstream pin is carried forward by default.
    candidates = [[restic, sqlite], [UPSTREAM, pins['pi_base'], sqlite, restic]]
    require(any(text == legacy_expression(base, old, sides) for old in candidates), 'unrecognized historical VPN policy')
    return sides, {current}, True


def owners(obj, path):
    fields = ['f:spec', 'f:validations']
    if obj['kind'] == 'CronJob':
        field, name = next((k, n) for k, n in CONTAINERS if path == POD_PATH + k + '/0/image')
        fields = ['f:' + k for k in ('spec', 'jobTemplate', 'spec', 'template', 'spec', field)]
        fields.extend(['k:' + json.dumps({'name': name}, separators=(',', ':')), 'f:image'])
    result = set()
    for entry in obj['metadata'].get('managedFields', []):
        if entry.get('subresource'):
            continue
        cursor = entry.get('fieldsV1', {})
        for field in fields:
            if field not in cursor:
                break
            cursor = cursor[field]
        else:
            require(entry.get('operation') in ('Apply', 'Update')
                    and (entry['manager'] != LEGACY or entry['operation'] == 'Update'), 'unexpected ownership mode')
            result.add(entry['manager'])
    require(result and result <= {MANAGER, LEGACY}, 'missing or unexpected field manager on ' + path)
    return sorted(result)


def changes(obj, value):
    """Only the atomic validations list or the two named image leaves."""
    meta = obj['metadata']
    tests = [('uid', meta['uid']), ('resourceVersion', meta['resourceVersion'])]
    checks = [{'op': 'test', 'path': '/metadata/' + key, 'value': old} for key, old in tests]
    checks.append({'op': 'test', 'path': '/metadata/labels/labweaver.io~1stage', 'value': meta['labels'][STAGE]})
    writes, managers = [], {}
    if obj['kind'] == VAP:
        original, = obj['spec']['validations']
        desired, = value
        require(original['message'] == desired['message'], 'refusing to change the historical validation message')
        checks.append({'op': 'test', 'path': '/spec/validations', 'value': obj['spec']['validations']})
        fields = [('/spec/validations/0/expression', original['expression'], desired['expression'])]
    else:
        require(obj['kind'] == 'CronJob', 'unsupported transition object')
        fields = []
        for (field, name), image in zip(CONTAINERS, value, strict=True):
            path = POD_PATH + field + '/0/'
            checks.append({'op': 'test', 'path': path + 'name', 'value': name})
            old = obj['spec']['jobTemplate']['spec']['template']['spec'][field][0]['image']
            fields.append((path + 'image', old, image))
    for path, old, new in fields:
        checks.append({'op': 'test', 'path': path, 'value': old})
        if new != old:
            managers[path] = owners(obj, path)
            writes.append({'op': 'replace', 'path': path, 'value': new})
    return (checks + writes if writes else []), managers


def quiet(cron, jobs, pods, now):
    # Never suspend, replay or reschedule the CronJob. Without an explicit
    # zone, the controller's previous scheduled instant supplies its UTC slot.
    status = cron.get('status', {})
    slot = None
    if cron['spec'].get('timeZone'):
        slot = 3 * 60 + 53
    elif status.get('lastScheduleTime'):
        last = datetime.fromisoformat(status['lastScheduleTime'].replace('Z', '+00:00')).astimezone(timezone.utc)
        slot = last.hour * 60 + last.minute
    now_minute = now.hour * 60 + now.minute
    near = 50 <= now.minute <= 56 if slot is None else abs((now_minute - slot + 720) % 1440 - 720) <= 3
    require(not status.get('active') and not near, 'retry outside the backup scheduling window or active run')
    for job in jobs:
        meta = job['metadata']
        owned = any(r.get('uid') == cron['metadata']['uid'] for r in meta.get('ownerReferences', []))
        labels = job['spec']['template'].get('metadata', {}).get('labels', {})
        if owned or labels.get(LABEL) == 'true':
            require(any(c['type'] in ('Complete', 'Failed') and c['status'] == 'True'
                        for c in job.get('status', {}).get('conditions', [])), 'backup Job not terminal')
    for pod in pods:
        if pod['metadata'].get('labels', {}).get(LABEL) == 'true':
            require(pod.get('status', {}).get('phase') in ('Succeeded', 'Failed'), 'backup Pod not terminal')


def merge(*sets):
    return {mode: set().union(*(s.get(mode, ()) for s in sets)) for mode in tailnet.COMPONENTS if any(s.get(mode) for s in sets)}


def pins_for(images):
    return {mode: {image} for mode, image in images.items()}


def observed_images(template, registry, mode):
    spec = template['spec']
    containers = spec.get('initContainers', []) + spec['containers']
    names = (mode, mode + '-config') if mode == tailnet.DNS else (mode,)
    images = {tailnet.trusted_image(registry, tailnet.COMPONENTS[mode], c['image'])
              for c in containers if c['name'] in names}
    require(len(images) <= 1, 'sidecar and config image disagree')
    if images:
        require(template['metadata']['labels']['app'] == tailnet.WORKLOADS[mode][1], 'wrong VPN sidecar workload')
    return images


def reviewed(plan, approval):
    require(approval.get('approved') is True and approval == {'approved': True, 'plan': plan},
            'missing, stale or cross-stage approval; inspect again')


def handoff(authorized, running, target, isolated):
    require(merge(authorized, running) == authorized, 'running VPN sidecars not admitted by current policy')
    if isolated:
        # An isolated approval can never add or roll a workload. Freeze the
        # controller pins and reject a partially rolled deployment up front.
        require(running == target, 'active VPN rollout; finish it before the isolated upgrade')
        return running
    # Keep a partially rolled predecessor even if its last Pod just exited:
    # a release isn't confirmed until both rollout checks have succeeded.
    during = merge(authorized, target)
    require(all(len(values) <= 2 for values in during.values()), 'finish the previous VPN rollout first')
    return during


def require_authority(managers, isolated):
    require(isolated or all(LEGACY not in m for m in managers.values()),
            'operator-managed fields; use vpn-inspect and explicitly approve vpn-upgrade')


class Upgrade:
    def __init__(self, stage, cluster_uid, site, lock, stage_dir, get, kubectl, adoptable, *, isolated):
        self.stage, self.ns = stage, 'lw-' + stage + '-vpn'
        self.registry, self.pins = site.registry, lock['platform_container_images']
        self.get, self.kube, self.adoptable = get, kubectl, adoptable
        self.base = [self.pins['headscale'], self.pins['tailscale']]
        self.policy, self.binding = objects(stage, '')
        self.vap = self.read(self.policy)
        self.bound = self.read(self.binding)
        self.cron = backup.headscale_cronjob(stage, site.local_node['name'], self.pins['restic'], self.pins['pi_base'])
        self.previous = self.read(self.cron)
        require(not self.bound or self.vap, 'binding without its VPN policy')
        require(not (isolated or self.previous) or (self.vap and self.bound and self.previous),
                'existing VPN upgrade needs the policy, binding and CronJob')
        if self.bound:
            validate_policy(self.bound, self.binding)
        self.old = trusted_pair(cron_pair(self.previous, self.cron), self.registry, self.pins) if self.previous else None
        selected, migration = tailnet.images_for_stage(stage_dir, self.registry, 'lw-' + stage, get)
        sqlite = migration or (self.old[1] if self.old else self.pins['pi_base'])
        self.target = (self.pins['restic'], sqlite)
        self.cron = backup.headscale_cronjob(stage, site.local_node['name'], *self.target)
        live = self.workloads()
        if selected is None:
            require(not live or live.keys() == tailnet.COMPONENTS.keys(), 'incomplete VPN sidecars without release')
            selected = live
        self.sidecars = live if isolated else selected
        current = self.old or self.target
        authorized, pairs, legacy = {}, {current}, False
        if self.vap:
            validate_policy(self.vap, self.policy)
            authorized, pairs, legacy = recognize(self.vap, stage, self.registry, self.pins, current)
        running = merge(pins_for(live), self.pod_images()) if self.vap else {}
        self.during = handoff(authorized, running, pins_for(self.sidecars), isolated)
        self.moving = bool(self.previous and (self.old != self.target or legacy or pairs != {self.target}))
        self.message = self.vap['spec']['validations'][0]['message'] if self.vap else MESSAGE
        self.bridge = self.validations({current, self.target}, self.during)
        self.final = self.validations({self.target}, pins_for(self.sidecars))
        self.policy['spec']['validations'] = self.bridge
        self.jobsafe()
        patch, policy_managers = changes(self.vap, self.bridge) if self.vap else ([], {})
        if self.vap and not patch and self.bridge != self.final:
            # A previous interruption may have left only the narrowing write;
            # reject an unapproved owner before touching any workloads.
            _, policy_managers = changes(self.vap, self.final)
        cron_patch, cron_managers = changes(self.previous, self.target) if self.previous else ([], {})
        require_authority({**policy_managers, **cron_managers}, isolated)
        if self.vap and self.previous:
            self.plan = {'stage': stage, 'clusterUid': cluster_uid, 'namespace': self.ns,
                         'policy': self.identity(self.vap), 'binding': self.identity(self.bound),
                         'cronJob': self.identity(self.previous), 'policyChanges': patch, 'imageChanges': cron_patch,
                         'fieldManagers': {**policy_managers, **cron_managers},
                         'activePair': list(self.old), 'newPair': list(self.target), 'finalValidations': self.final}
        self.isolated = isolated

    @staticmethod
    def identity(obj):
        return {**{k: obj['metadata'][k] for k in ('name', 'uid', 'resourceVersion')},
                'specSha256': hashlib.sha256(json.dumps(obj['spec'], sort_keys=True).encode()).hexdigest()}

    def validations(self, pairs, images):
        return [{'expression': tailnet.image_fence(self.stage, self.base, pairs, images), 'message': self.message}]

    def read(self, target):
        meta = target['metadata']
        args = ['-n', meta['namespace']] if 'namespace' in meta else []
        raw = self.kube(*args, 'get', target['kind'], meta['name'], '--show-managed-fields', '--ignore-not-found', '-o', 'json')
        if not raw.strip():
            return None
        obj = json.loads(raw)
        validate_ownership(obj, target)
        self.adoptable(obj, target)
        return obj

    def workloads(self):
        result = {}
        for mode, (kind, name) in tailnet.WORKLOADS.items():
            obj = self.get(kind, name, self.ns)
            if obj:
                pins = observed_images(obj['spec']['template'], self.registry, mode)
                if pins:
                    result[mode], = pins
        return result

    def listing(self, kind):
        return json.loads(self.kube('-n', self.ns, 'get', kind, '-o', 'json'))['items']

    def pod_images(self):
        result = {}
        for pod in self.listing('pods'):
            if pod.get('status', {}).get('phase') not in ('Succeeded', 'Failed'):
                for mode in tailnet.COMPONENTS:
                    images = observed_images(pod, self.registry, mode)
                    if images:
                        result.setdefault(mode, set()).update(images)
        return result

    def jobsafe(self):
        if self.moving:
            quiet(self.previous, self.listing('jobs'), self.listing('pods'), datetime.now(timezone.utc))

    def patch(self, obj, desired, dry_run=False):
        operations, managers = changes(obj, desired)
        if not operations:
            return obj
        require_authority(managers, self.isolated)
        meta = obj['metadata']
        args = ['-n', meta['namespace']] if 'namespace' in meta else []
        args.extend(['patch', obj['kind'], meta['name'], '--type=json', '--patch-file=/dev/stdin',
                     '--field-manager=' + MANAGER, '-o', 'json'])
        if dry_run:
            args.append('--dry-run=server')
        result = json.loads(self.kube(*args, data=json.dumps(operations).encode()))
        require(result['metadata']['uid'] == meta['uid'], 'patch returned a different UID')
        expected_spec = copy.deepcopy(obj['spec'])
        if obj['kind'] == VAP:
            validate_policy(result, self.policy)
            expected_spec['validations'] = desired
        else:
            require(cron_pair(result, self.cron) == desired, 'backup patch changed in admission')
            for (field, _), image in zip(CONTAINERS, desired, strict=True):
                expected_spec['jobTemplate']['spec']['template']['spec'][field][0]['image'] = image
        require(result['spec'] == expected_spec, 'unexpected mutation outside authorized fields')
        return result

    def unchanged(self, target, previous):
        actual = self.read(target)
        require(actual and self.identity(actual) == self.identity(previous), 'UID or revision changed; inspect again')
        return actual

    def observe(self, expected):
        # Wait for admissionregistration's type checker, not a fixed delay.
        deadline = time.monotonic() + 45
        while True:
            obj = self.read(self.policy)
            require(obj and obj['metadata']['uid'] == expected['metadata']['uid']
                    and obj['spec'] == expected['spec'], 'policy changed before admission check')
            status = obj.get('status', {})
            if status.get('observedGeneration') == obj['metadata']['generation']:
                require(not (status.get('typeChecking') or {}).get('expressionWarnings'), 'invalid VPN admission expression')
                self.vap = obj
                return
            require(time.monotonic() < deadline, 'policy generation not observed; inspect again')
            time.sleep(1)

    def _expected_policy_current(self, expected):
        obj = self.read(self.policy)
        if not obj:
            return False
        meta = obj.get('metadata', {})
        expected_meta = expected.get('metadata', {})
        return (meta.get('uid') == expected_meta.get('uid')
                and meta.get('generation') == expected_meta.get('generation')
                and obj.get('spec') == expected.get('spec'))

    def _temporary_denial(self, error, expected):
        validations = expected.get('spec', {}).get('validations')
        if not isinstance(validations, list) or len(validations) != 1:
            return False
        message = validations[0].get('message')
        if message not in (OLD_MESSAGE, MESSAGE):
            return False
        denials = getattr(error, 'admission_denials', None)
        if denials is None:
            # Compatibility for explicit test doubles or other structured
            # wrappers that expose only an explicit error message, never locals.
            denials = parse_admission_denials(str(error))
        return any(isinstance(denial, dict)
                   and denial.get('policy') == self.policy['metadata']['name']
                   and denial.get('binding') == self.binding['metadata']['name']
                   and denial.get('message') == message
                   for denial in denials)

    def probe(self, pairs, modes, *, cas=False):
        # A server-side dry run also exercises the binding and the apiserver's
        # admission cache. No Job, secret, PVC or actual Pod is created.
        expected = copy.deepcopy(self.vap) if cas else None
        if cas:
            validations = expected.get('spec', {}).get('validations') if expected else None
            require(isinstance(validations, list) and len(validations) == 1
                    and validations[0].get('message') in (OLD_MESSAGE, MESSAGE)
                    and validations == [{'expression': tailnet.image_fence(self.stage, self.base, pairs, modes),
                                         'message': validations[0]['message']}],
                    'admission probe is not authorized by the confirmed policy')
        deadline = time.monotonic() + 45 if cas else None

        def pod(labels, containers, init):
            spec = {'restartPolicy': 'Never', 'automountServiceAccountToken': False,
                    'containers': [{'name': name, 'image': image} for name, image in containers]}
            if init:
                spec['initContainers'] = [{'name': name, 'image': image} for name, image in init]
            data = {'apiVersion': 'v1', 'kind': 'Pod', 'metadata': {'namespace': self.ns,
                    'generateName': 'vpn-admission-', 'labels': {STAGE: self.stage, **labels}}, 'spec': spec}
            encoded = json.dumps(data).encode()
            last_error = None
            while True:
                if cas and last_error is not None and not self._expected_policy_current(expected):
                    raise ValueError('VPN upgrade: admission policy changed during cache wait') from last_error
                try:
                    self.kube('-n', self.ns, 'create', '--dry-run=server', '-o', 'name', '-f', '-', data=encoded)
                    return
                except Exception as error:
                    if not cas or not self._temporary_denial(error, expected):
                        raise
                    if not self._expected_policy_current(expected):
                        raise
                    if time.monotonic() >= deadline:
                        raise
                    time.sleep(1)
                    last_error = error

        for restic, sqlite in sorted(pairs):
            pod({'app': 'lw-headscale-backup', LABEL: 'true'}, [('restic', restic)], [('sqlite-backup', sqlite)])
        for mode, images in modes.items():
            for image in images:
                app = tailnet.WORKLOADS[mode][1]
                init = [(mode + '-config', image)] if mode == tailnet.DNS else []
                pod({'app': app}, [(mode, image)], init)

    def inspect(self):
        self.patch(self.vap, self.bridge, dry_run=True)
        self.patch(self.previous, self.target, dry_run=True)
        return {'approved': False, 'plan': self.plan}

    def guard_apply(self, existing, desired):
        # The normal full CronJob SSA may reconcile scripts and resources, but
        # it cannot race the CAS into silently replacing someone else's images.
        if desired['kind'] == 'CronJob':
            require(desired == self.cron and bool(existing) == bool(self.previous), 'backup object appeared or disappeared')
            if existing:
                require(existing['metadata']['uid'] == self.previous['metadata']['uid']
                        and cron_pair(existing, self.cron) == self.target, 'backup images changed before reconciliation')
        if desired['kind'] in (VAP, BINDING):
            require(existing is None, 'admission object appeared during initial install')

    def start(self, *, apply=None, approval=None):
        if self.isolated:
            reviewed(self.plan, approval)
            require(self.workloads() == self.sidecars and merge(self.pod_images(), self.during) == self.during,
                    'sidecar inventory changed; inspect again')
        if self.vap:
            self.unchanged(self.policy, self.vap)
            if self.bound:
                self.unchanged(self.binding, self.bound)
            if self.previous:
                self.unchanged(self.cron, self.previous)
                self.patch(self.previous, self.target, dry_run=True)
            self.patch(self.vap, self.bridge, dry_run=True)
            self.jobsafe()
            before = self.vap
            self.vap = self.patch(before, self.bridge)
            confirmed_cas = self.vap is not before
        else:
            apply(self.policy)
            self.vap = self.read(self.policy)
            confirmed_cas = False
        if not self.bound:
            apply(self.binding)
            self.bound = self.read(self.binding)
        validate_policy(self.bound, self.binding)
        self.observe(self.vap)
        self.probe({self.old or self.target, self.target}, self.during, cas=confirmed_cas)
        if self.moving:
            self.jobsafe()
            self.unchanged(self.binding, self.bound)
            self.unchanged(self.policy, self.vap)
            self.previous = self.patch(self.previous, self.target)
            self.previous = self.unchanged(self.cron, self.previous)
            require(cron_pair(self.previous, self.cron) == self.target, 'CronJob did not retain new images')
            self.jobsafe()
            self.narrow(self.validations({self.target}, self.during), self.during)
        if self.isolated:
            self.finish()

    def narrow(self, desired, images):
        if self.vap['spec']['validations'] != desired:
            self.unchanged(self.binding, self.bound)
            self.unchanged(self.policy, self.vap)
            self.unchanged(self.cron, self.previous)
            self.patch(self.vap, desired, dry_run=True)
            self.jobsafe()
            updated = self.patch(self.vap, desired)
            self.observe(updated)
            self.probe({self.target}, images, cas=True)

    def finish(self):
        if self.during != pins_for(self.sidecars):
            for kind, name in tailnet.WORKLOADS.values():
                self.kube('-n', self.ns, 'rollout', 'status', kind + '/' + name, '--timeout=5m')
            deadline = time.monotonic() + 90
            while self.pod_images() != pins_for(self.sidecars):
                require(time.monotonic() < deadline, 'old or missing VPN Pods; retain bridge until retry')
                time.sleep(2)
            require(self.workloads() == self.sidecars, 'VPN templates changed during rollover')
        cron = self.read(self.cron)
        require(cron and (not self.previous or cron['metadata']['uid'] == self.previous['metadata']['uid'])
                and cron_pair(cron, self.cron) == self.target, 'CronJob changed during release')
        self.previous = cron
        self.narrow(self.final, pins_for(self.sidecars))
        self.unchanged(self.binding, self.bound)
        self.unchanged(self.policy, self.vap)
