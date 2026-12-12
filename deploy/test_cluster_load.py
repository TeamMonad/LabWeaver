"""Offline contract and accounting edge cases. These are not cluster evidence."""
import importlib.util
import sys
import unittest
import uuid
from copy import deepcopy
from decimal import Decimal
from pathlib import Path
from types import SimpleNamespace

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location('capacity', Path(__file__).with_name('cluster-load-test.py'))
capacity = importlib.util.module_from_spec(spec)
spec.loader.exec_module(capacity)


def uid(n):
    return str(uuid.UUID(int=n))


def sandbox(n, status='creating'):
    return {'sandboxId': uid(n), 'resourceId': uid(n + 100), 'status': status}


def pod(n, phase='Running', ready=True, scheduled=None):
    labels = {'labweaver.io/owner-id': uid(n), 'labweaver.io/resource-id': uid(n + 100)}
    conditions = [{'type': 'Ready', 'status': str(ready)}]
    if scheduled:
        conditions.append({'type': 'PodScheduled', 'status': 'False', 'reason': 'Unschedulable', 'message': scheduled})
    resources = {k: {'cpu': '1000m', 'memory': '2048Mi'} for k in ('requests', 'limits')}
    return {'metadata': {'labels': labels, 'annotations': {'kueue.x-k8s.io/queue-name': 'tasks'}},
            'spec': {'containers': [{'name': 'runtime', 'resources': resources}]},
            'status': {'phase': phase, 'conditions': conditions}}


class Scheduling(unittest.TestCase):
    def test_capacity_stops_on_pressure_even_if_ready_or_other_nodes_are_idle(self):
        healthy = {'status': {'conditions': [
            {'type': name, 'status': 'True' if name == 'Ready' else 'False'}
            for name in ('Ready', 'DiskPressure', 'MemoryPressure', 'PIDPressure')
        ]}}
        capacity.require_healthy_nodes([healthy])
        for state in ('True', 'Unknown', None):
            affected = deepcopy(healthy)
            conditions = affected['status']['conditions']
            if state is None:
                conditions.pop(1)
            else:
                conditions[1]['status'] = state
            with self.assertRaisesRegex(capacity.LoadTestError, 'DiskPressure'):
                capacity.require_healthy_nodes([healthy, affected])

    def test_only_correlated_api_and_pod_ready_count(self):
        rows = {uid(i): sandbox(i, 'ready' if i > 1 else 'creating') for i in (1, 2, 3)}
        records = [dict(sandbox(i), tRequest=10) for i in (1, 2, 3)]
        pods = [pod(1), pod(2, ready=False), pod(3), pod(9)]
        sample, ready, blocked, failed = capacity.observe(records, rows, pods, 13, None)
        self.assertEqual((sample['running'], sample['ready']), (3, 1))
        self.assertEqual((ready, blocked, failed), ([records[2]], [], []))
        self.assertEqual((ready[0]['status'], ready[0]['latencySeconds']), ('ready', 3))
        self.assertNotIn('tReady', records[1])
        pods[2]['spec']['containers'][0]['resources']['requests']['cpu'] = '250m'
        with self.assertRaisesRegex(capacity.LoadTestError, 'allocation'):
            capacity.observe(records, rows, pods, 14, None)

    def test_optional_resource_binding_cannot_prove_readiness_or_deletion(self):
        record = {'sandboxId': uid(1), 'tRequest': 1, 'status': 'creating'}
        row = {'sandboxId': uid(1), 'status': 'creating'}
        rows = {uid(1): row}
        for pending in (row, dict(row, resourceId=None)):
            _, ready, _, failed = capacity.observe([record], {uid(1): pending}, [pod(1)], 2, None)
            self.assertEqual((ready, failed), ([], []))
        row['status'] = 'ready'
        _, ready, _, failed = capacity.observe([record], rows, [pod(1)], 3, None)
        self.assertEqual(ready, [])
        self.assertIn('resourceId', failed[0][1])
        record.update(resourceId=uid(101), deleteStatus='deleting')
        row['status'] = 'deleted'
        sample, _, _, _ = capacity.observe([record], rows, [pod(1)], 4, None)
        self.assertEqual(sample['deleting'], 1)
        self.assertNotIn('tDeleted', record)
        capacity.observe([record], rows, [], 5, None)
        self.assertEqual(record['tDeleted'], 5)

    def test_vanished_and_async_failed_are_not_unsettled_successes(self):
        records = [sandbox(1), sandbox(2)]
        rows = {uid(2): dict(sandbox(2, 'failed'), failure={'diagnosticCode': 'resource_creation_failed',
                                                          'detail': 'not for reports'})}
        _, ready, _, failed = capacity.observe(records, rows, [pod(1), pod(2)], 15, None)
        self.assertEqual(ready, [])
        self.assertEqual([record['status'] for record, _ in failed], ['missing', 'failed'])
        self.assertIn('resource_creation_failed', failed[1][1])
        self.assertNotIn('not for reports', failed[1][1])

    def test_only_current_scheduler_capacity_decisions_form_queue(self):
        reasons = ['2 Insufficient cpu, 1 node(s) had untolerated taint', 'Insufficient memory',
                   'pod has unbound immediate PersistentVolumeClaims', None]
        pods = [pod(i, 'Pending', False, reason) for i, reason in enumerate(reasons, 1)]
        pods[-1]['status']['containerStatuses'] = [{'state': {'waiting': {'reason': 'ErrImagePull'}}}]
        records = [sandbox(i) for i in range(1, 5)]
        rows = {r['sandboxId']: r.copy() for r in records}
        sample, _, blocked, _ = capacity.observe(records, rows, pods, 10, None)
        self.assertEqual([r['sandboxId'] for r in blocked], [uid(1), uid(2)])
        self.assertEqual(sample['pendingReasons'], {'insufficient_cpu': 1, 'insufficient_memory': 1,
                                                   'pvc_unbound': 1, 'image_pull': 1})
        pods[0]['status']['conditions'][-1]['status'] = 'True'
        self.assertNotIn(capacity.classify_pending(pods[0]), capacity.CAPACITY)

    def test_queue_larger_than_half_and_distinct_running_ready_latencies(self):
        self.assertEqual(capacity.release_count(60, 40), 40)
        self.assertEqual(capacity.release_count(30, 70), 30)
        donor = dict(sandbox(1, 'ready'), deleteStatus='requested', tReady=10)
        waiting = dict(sandbox(2), tRequest=4, reasonAtRelease='insufficient_cpu')
        records = [donor, waiting]
        rows = {uid(1): sandbox(1, 'deleting'), uid(2): sandbox(2)}
        sample, ready, _, _ = capacity.observe(records, rows, [pod(1), pod(2)], 42, 40)
        self.assertEqual((sample['deleting'], ready), (1, []))
        rows[uid(1)]['status'] = 'deleted'
        capacity.observe(records, rows, [pod(1), pod(2)], 44, 40)
        self.assertNotIn('tDeleted', donor)
        rows[uid(2)]['status'] = 'ready'
        capacity.observe(records, rows, [pod(2)], 47, 40)
        self.assertEqual((donor['tDeleted'], waiting['drainRunningSeconds'], waiting['drainReadySeconds']), (47, 2, 7))
        self.assertEqual((waiting['status'], waiting['latencySeconds']), ('ready', 43))

    def test_wrong_owner_or_changed_resource_is_not_a_drained_slot(self):
        other = pod(1)
        other['metadata']['labels']['labweaver.io/owner-id'] = uid(2)
        with self.assertRaisesRegex(capacity.LoadTestError, 'ownership'):
            capacity.observe([sandbox(1)], {uid(1): sandbox(1)}, [other], 1, None)
        with self.assertRaisesRegex(capacity.LoadTestError, 'resource identity'):
            capacity.observe([sandbox(1)], {uid(1): dict(sandbox(1), resourceId=uid(202))}, [], 1, None)


    def test_acceptance_rejects_unconfirmed_ready_deletion_or_billing(self):
        record = {'sandboxId': uid(1), 'status': 'ready', 'tReady': 10, 'latencySeconds': 8, 'accepted': True,
                  'releaseConfirmed': True, 'deleteStatus': 'deleted', 'tDeleted': 50}
        report = {'creation': {'records': [record], 'requested': 1}, 'sampling': {'samples': []},
                  'release': {'waves': [{'sandboxIds': [uid(1)]}], 'pendingAtRelease': 0},
                  'cleanup': {'deleted': 1, 'failed': 0, 'limitsRestored': True, 'accountsDisabled': 0},
                  'accounts': {'created': 0}, 'credits': {'verified': True}, 'failures': []}
        for missing in ('tReady', 'tDeleted', 'releaseConfirmed', 'credits'):
            case = deepcopy(report)
            if missing == 'credits':
                case['credits'] = {'applicable': False, 'verified': False}
            else:
                del case['creation']['records'][0][missing]
            capacity.finalize(case)
            self.assertFalse(case['passed'], missing)
            if missing == 'tReady':
                self.assertEqual(case['creation']['incomplete'], 1)
        capacity.finalize(report)
        self.assertTrue(report['passed'])


class ScopeAndPaging(unittest.TestCase):
    def test_lost_receipt_discovery_never_adopts_project_neighbors(self):
        run = capacity.Run(SimpleNamespace(), {'runId': 'case', 'creation': {'records': []}, 'cleanup': {}}, None)
        run.project, run.sandboxes = uid(100), '/api/v1/sandboxes?projectId=' + uid(100)
        run.accounts = [{'subject': uid(88)}]
        record = {'index': 0, 'externalSessionId': 'case-0000'}
        own = dict(sandbox(1), projectId=run.project, issuer='site', subjectId=uid(88), externalSessionId='case-0000')
        other = dict(own, sandboxId=uid(2), externalSessionId='case-0000-other')
        prefix = run.sandboxes + '&limit=200'
        pages = {prefix: {'items': [other], 'nextCursor': 'x+/='},
                 prefix + '&cursor=x%2B%2F%3D': {'items': [own], 'nextCursor': None}}
        run.portal = SimpleNamespace(issuer='site', get=pages.get)
        self.assertEqual(set(run.listing([record])), {uid(1)})
        self.assertEqual(record['sandboxId'], uid(1))
        for change in ({'issuer': 'other'}, {'subjectId': uid(89)}, {'projectId': uid(99)}, {'sandboxId': uid(20)}):
            with self.assertRaisesRegex(capacity.LoadTestError, 'run and subject'):
                run.identify(record, dict(own, **change))

    def test_incomplete_or_cyclic_pages_and_lost_checkpoint_fail(self):
        for page in ({'items': []}, {'items': [], 'nextCursor': 'more'}, {'nextCursor': None}):
            with self.assertRaises(capacity.LoadTestError):
                list(capacity.items({'/test?limit=200': page}, '/test'))
        page = {'items': [{'id': uid(1)}], 'nextCursor': 'cycle'}
        with self.assertRaisesRegex(capacity.LoadTestError, 'cyclic'):
            list(capacity.items({'/test?limit=200': page, '/test?limit=200&cursor=cycle': page}, '/test'))
        page = {'items': [{'id': uid(2)}], 'nextCursor': None}
        with self.assertRaisesRegex(capacity.LoadTestError, 'checkpoint'):
            list(capacity.items({'/test?limit=200': page}, '/test', until=uid(1)))

    def test_quota_preserves_unrelated_dimensions_and_rejects_concurrent_restore(self):
        previous = {'projectId': uid(1), 'revision': 3, 'isDefault': False, 'cpu': '1500m', 'memory': '256Gi',
                    'storageGiB': 40, 'gpu': 1, 'vmCount': 4, 'privilegedContainers': True}
        path = '/api/v1/admin/project-limits/' + uid(1)
        source = {path: previous}
        quota = capacity.ProjectQuota(source, uid(1))
        quota.applied = capacity.required_limits(previous, 100)
        self.assertEqual(quota.applied, {'cpu': '100', 'memory': '256Gi', 'storageGiB': 500,
                                         'gpu': 1, 'vmCount': 4, 'privilegedContainers': True})
        source[path] = dict(previous, **quota.applied, revision=5)
        with self.assertRaisesRegex(capacity.LoadTestError, 'concurrently'):
            quota.restore()
        source[path] = dict(previous, **quota.applied, revision=4)
        source[path]['vmCount'] = 3
        with self.assertRaisesRegex(capacity.LoadTestError, 'concurrently'):
            quota.restore()

    def test_operation_success_cannot_hide_rejected_or_wrong_account(self):
        path = '/api/v1/projects/operations/' + uid(11)
        receipt = {'operationId': uid(11), 'statusUrl': path}
        row = {'username': 'slot', 'accountId': uid(1), 'status': 'rejected'}
        operation = {'operationId': uid(11), 'action': 'disableAccount', 'objectId': uid(1),
                     'status': 'succeeded', 'result': {'rows': [row]}}
        with self.assertRaisesRegex(capacity.LoadTestError, 'rejected'):
            capacity.account_operation({path: operation}, receipt, 'disableAccount', 'slot', uid(1))
        row['status'] = 'accepted'
        with self.assertRaisesRegex(capacity.LoadTestError, 'different account'):
            capacity.account_operation({path: operation}, receipt, 'disableAccount', 'slot', uid(2))


class Credits(unittest.TestCase):
    def setUp(self):
        self.rid = uid(101)
        self.before = {'account': {'balance': '100.000000', 'spent': '2.000000', 'revision': 7}}
        self.after = {'account': {'balance': '99.200000', 'spent': '2.800000', 'revision': 10},
                      'usage': {}, 'charges': {}, 'entries': {}}
        self.rates = {}
        # 30s * 12 Credits/hour * (1 + 2 + 5) = 0.8 Credits.
        for n, (meter, resource_class, allocation) in enumerate((('vcpu_hour', 'container', 1),
                                                               ('gib_memory_hour', 'container', 2),
                                                               ('gib_storage_hour', 'volume', 5)), 1):
            rate = {'meter': meter, 'resourceClass': resource_class, 'creditsPerUnit': '12.000000',
                    'effectiveFrom': '2026-01-01T00:00:00Z'}
            self.rates[uid(n + 10)] = rate
            interval = {'allocated': str(allocation), 'startsAt': '2026-01-02T00:00:00+00:00',
                        'endsAt': '2026-01-02T00:00:30+00:00'}
            self.after['usage'][uid(n)] = dict(interval, resourceId=self.rid, resourceUid=uid(102),
                                               incarnation='first', sequence='0', meter=meter,
                                               resourceClass=resource_class, measurementStatus='known', settled=True,
                                               quantity=('0.008333', '0.016666', '0.041666')[n - 1])
            amount = Decimal(allocation) / 10
            self.after['charges'][uid(n + 20)] = dict(interval, intervalId=uid(n), rateVersionId=uid(n + 10),
                                                      amount=str(amount))
            self.after['entries'][uid(n + 30)] = {'kind': 'charge', 'chargeId': uid(n + 20), 'amount': str(-amount)}

    def verify(self):
        return capacity.verify_credits(self.before, self.after, {self.rid}, self.rates)

    def test_first_numeric_zero_and_wire_text_zero_are_one_native_sequence(self):
        first = self.after['usage'][uid(1)]
        first['sequence'] = 0
        self.assertEqual(Decimal(self.verify()['chargeTotal']), Decimal('0.8'))
        self.after['usage'][uid(4)] = dict(first, sequence='0')
        with self.assertRaisesRegex(capacity.LoadTestError, 'duplicate native usage identity'):
            self.verify()

    def test_missing_or_malformed_usage_identity_is_not_sequence_zero(self):
        first = self.after['usage'][uid(1)]
        del first['sequence']
        with self.assertRaisesRegex(capacity.LoadTestError, 'sequence'):
            self.verify()
        for value in (None, '', False, -1, 0.0, '0.0', '00', 2**63):
            first['sequence'] = value
            with self.assertRaisesRegex(capacity.LoadTestError, 'sequence'):
                self.verify()
        first['sequence'] = '0'
        del first['resourceId']
        with self.assertRaisesRegex(capacity.LoadTestError, 'resourceId'):
            self.verify()

    def test_split_charges_and_unknown_shutdown_gap(self):
        original = self.after['charges'][uid(21)]
        self.after['usage'][uid(4)] = dict(self.after['usage'][uid(1)], sequence='1',
                                            startsAt=original['endsAt'], endsAt='2026-01-02T00:00:31Z',
                                            measurementStatus='measurement_unknown', allocated=None,
                                            quantity=None, settled=False)
        self.after['charges'][uid(24)] = dict(original, startsAt='2026-01-02T00:00:15Z', amount='0.05')
        original.update(endsAt='2026-01-02T00:00:15Z', amount='0.05')
        self.after['entries'][uid(31)]['amount'] = '-0.05'
        self.after['entries'][uid(34)] = {'kind': 'charge', 'chargeId': uid(24), 'amount': '-0.05'}
        self.after['account']['revision'] += 1
        self.assertEqual(Decimal(self.verify()['chargeTotal']), Decimal('0.8'))
        self.after['charges'][uid(24)]['intervalId'] = uid(4)
        with self.assertRaisesRegex(capacity.LoadTestError, 'unknown measurement'):
            self.verify()

    def test_duplicate_debits_duplicate_slices_and_usage_identity(self):
        self.after['entries'][uid(34)] = deepcopy(self.after['entries'][uid(31)])
        with self.assertRaisesRegex(capacity.LoadTestError, 'duplicate charge debit'):
            self.verify()
        self.after['charges'][uid(24)] = deepcopy(self.after['charges'][uid(21)])
        with self.assertRaisesRegex(capacity.LoadTestError, 'overlapping'):
            self.verify()
        self.after['usage'][uid(4)] = deepcopy(self.after['usage'][uid(1)])
        with self.assertRaisesRegex(capacity.LoadTestError, 'native usage'):
            self.verify()

    def test_missing_zero_unrelated_or_unsettled_does_not_prove_consumption(self):
        original = self.after['usage'][uid(1)]
        for change in ({'settled': False}, {'resourceId': uid(999)}, {'allocated': '2.0'}, {'quantity': '1.0'}):
            self.after['usage'][uid(1)] = dict(original, **change)
            with self.assertRaises(capacity.LoadTestError):
                self.verify()
        self.after['usage'][uid(1)] = original
        for rate in self.rates.values():
            rate['creditsPerUnit'] = '0'
        for field in ('entries', 'charges'):
            for row in self.after[field].values():
                row['amount'] = '0'
        self.after['account'].update(balance='100', spent='2')
        with self.assertRaisesRegex(capacity.LoadTestError, 'nonzero'):
            self.verify()
        self.after['entries'].clear()
        with self.assertRaisesRegex(capacity.LoadTestError, 'no real usage'):
            self.verify()

    def test_matching_debits_alone_cannot_disguise_overbilling(self):
        self.after['charges'][uid(21)]['amount'] = '0.2'
        self.after['entries'][uid(31)]['amount'] = '-0.2'
        self.after['account'].update(balance='99.1', spent='2.9')
        with self.assertRaisesRegex(capacity.LoadTestError, 'published rates'):
            self.verify()

    def test_balance_spent_and_entry_completeness_are_independent(self):
        account = self.after['account']
        for change in ({'balance': '99.1'}, {'spent': '2.9'}, {'revision': 9}):
            self.after['account'] = dict(account, **change)
            with self.assertRaisesRegex(capacity.LoadTestError, 'delta mismatch'):
                self.verify()
        self.after['entries'].pop(uid(31))
        with self.assertRaisesRegex(capacity.LoadTestError, 'missing ledger'):
            self.verify()

    def test_mixed_revision_snapshot_is_discarded(self):
        project = uid(1)
        base = '/api/v1/billing/projects/' + project + '/'
        accounts = iter([dict(self.before['account'], projectId=project), dict(self.after['account'], projectId=project)])
        pages = {base + kind + '?limit=1': {'items': [], 'nextCursor': None} for kind in capacity.HISTORY}
        def read(path):
            return next(accounts) if path == base + 'account' else pages[path]
        self.assertIsNone(capacity.billing_snapshot(SimpleNamespace(get=read), project))


if __name__ == '__main__':
    unittest.main()
