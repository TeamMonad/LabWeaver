"""Offline checks for shared platform reconciliation. No cluster required."""
import json
from pathlib import Path
import sys
import unittest

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import cluster_platform as platform


class Recorder:
    def __init__(self, nodes):
        self.nodes = nodes
        self.calls = []

    def __call__(self, *args, **kwargs):
        self.calls.append(args)
        if args == ('get', 'nodes', '-o', 'json'):
            return json.dumps({'items': self.nodes})
        if args[:2] == ('patch', 'node'):
            return '{}'
        raise AssertionError('unexpected kubectl call: ' + repr(args))

    def patches(self):
        found = []
        for args in self.calls:
            if args[:2] == ('patch', 'node'):
                found.append((args[2], json.loads(args[args.index('-p') + 1])))
        return found


def make_node(uid, address, labels=None, version='7'):
    return {
        'metadata': {'name': 'node-' + uid, 'uid': uid, 'resourceVersion': version, 'labels': dict(labels or {})},
        'status': {'addresses': [{'type': 'InternalIP', 'address': address}]},
    }


def receipt(nodes):
    return {'retainedObjects': [{'kind': 'Node', 'uid': node['metadata']['uid']} for node in nodes]
                               + [{'kind': 'Namespace', 'uid': 'ignored'}]}


def probe(address, products=(), gpu=None, direct=True):
    return {'address': address, 'gpu': bool(products) if gpu is None else gpu,
            'gpuProducts': list(products), 'egressDirect': direct}


class NodeLabelTests(unittest.TestCase):
    def test_single_host_gpu_product_adds_label_and_preserves_other_labels(self):
        node = make_node('uid-c', '10.0.0.3', {
            'kubernetes.io/hostname': 'node-uid-c',
            'labweaver.io/node-group': 'gpu-pool',
            'nvidia.com/device-plugin.config': 'exclusive',
            'example.edu/owner': 'ops',
        })
        kubectl = Recorder([node])
        applied = platform.node_labels(kubectl, receipt([node]), [probe('10.0.0.3', ['Tesla P40'])])
        patches = kubectl.patches()
        self.assertEqual(len(patches), 1)
        name, ops = patches[0]
        self.assertEqual(name, 'node-uid-c')
        self.assertEqual(ops[:2], [
            {'op': 'test', 'path': '/metadata/uid', 'value': 'uid-c'},
            {'op': 'test', 'path': '/metadata/resourceVersion', 'value': '7'},
        ])
        self.assertEqual(ops[2]['op'], 'replace')
        self.assertEqual(ops[2]['path'], '/metadata/labels')
        labels = ops[2]['value']
        self.assertEqual(labels['nvidia.com/gpu.product'], 'Tesla-P40')
        self.assertEqual(labels['labweaver.io/node-group'], 'gpu-pool')
        self.assertEqual(labels['nvidia.com/device-plugin.config'], 'exclusive')
        self.assertEqual(labels['example.edu/owner'], 'ops')
        self.assertEqual(labels['kubernetes.io/hostname'], 'node-uid-c')
        for key in ('labweaver.io/worker', 'labweaver.io/runsc-verified', 'labweaver.io/user-runtime',
                    'labweaver.io/gpu-node', 'labweaver.io/egress-direct'):
            self.assertEqual(labels[key], 'true')
        self.assertEqual(applied, [{'node': 'node-uid-c', 'uid': 'uid-c', 'gpuNode': True, 'egressDirect': True}])

    def test_repeated_identical_gpu_products_are_one_model(self):
        node = make_node('uid-c', '10.0.0.3')
        kubectl = Recorder([node])
        platform.node_labels(kubectl, receipt([node]), [probe('10.0.0.3', ['Tesla P40', 'Tesla P40'])])
        labels = kubectl.patches()[0][1][2]['value']
        self.assertEqual(labels['nvidia.com/gpu.product'], 'Tesla-P40')

    def test_mixed_empty_unknown_and_invalid_products_are_rejected_without_patching(self):
        node = make_node('uid-c', '10.0.0.3')
        invalid = [
            (['Tesla P40', 'Tesla V100-SXM2-16GB'], True),
            ([], True),
            ([''], True),
            (['   '], True),
            (['unknown'], True),
            (['Unknown'], True),
            (['NVIDIA:P40'], True),
            (['-Tesla P40'], True),
            (['Tesla P40 '], True),
            (['Tesla\tP40'], True),
            (['A' * 64], True),
            ([42], True),
            (['Tesla P40'], False),
        ]
        for products, gpu in invalid:
            with self.subTest(products=products, gpu=gpu):
                kubectl = Recorder([node])
                with self.assertRaises(ValueError):
                    platform.node_labels(kubectl, receipt([node]), [probe('10.0.0.3', products, gpu=gpu)])
                self.assertEqual(kubectl.patches(), [])
        for products in ('Tesla P40', None):
            with self.subTest(products=products):
                kubectl = Recorder([node])
                fact = probe('10.0.0.3', ['Tesla P40'])
                fact['gpuProducts'] = products
                with self.assertRaises(ValueError):
                    platform.node_labels(kubectl, receipt([node]), [fact])
                self.assertEqual(kubectl.patches(), [])
        kubectl = Recorder([node])
        with self.assertRaises(ValueError):
            platform.node_labels(kubectl, receipt([node]),
                                 [{'address': '10.0.0.3', 'gpu': True, 'egressDirect': True}])
        self.assertEqual(kubectl.patches(), [])

    def test_existing_conflicting_label_is_rejected_before_any_patch(self):
        first = make_node('uid-a', '10.0.0.1')
        second = make_node('uid-b', '10.0.0.2', {'nvidia.com/gpu.product': 'Tesla-V100'})
        kubectl = Recorder([first, second])
        with self.assertRaisesRegex(ValueError, 'conflicts with observed product'):
            platform.node_labels(kubectl, receipt([first, second]), [
                probe('10.0.0.1', ['Tesla P40']),
                probe('10.0.0.2', ['Tesla P40']),
            ])
        self.assertEqual(kubectl.patches(), [])

    def test_existing_matching_product_label_is_not_overwritten(self):
        complete = {
            'nvidia.com/gpu.product': 'Tesla-P40',
            'labweaver.io/worker': 'true',
            'labweaver.io/runsc-verified': 'true',
            'labweaver.io/user-runtime': 'true',
            'labweaver.io/gpu-node': 'true',
            'labweaver.io/egress-direct': 'true',
            'labweaver.io/node-group': 'general',
        }
        node = make_node('uid-c', '10.0.0.3', complete)
        kubectl = Recorder([node])
        platform.node_labels(kubectl, receipt([node]), [probe('10.0.0.3', ['Tesla P40'])])
        self.assertEqual(kubectl.patches(), [])

        sparse = make_node('uid-d', '10.0.0.4', {
            'nvidia.com/gpu.product': 'Tesla-P40',
            'example.edu/keep': 'yes',
        })
        kubectl = Recorder([sparse])
        platform.node_labels(kubectl, receipt([sparse]), [probe('10.0.0.4', ['Tesla P40'])])
        labels = kubectl.patches()[0][1][2]['value']
        self.assertEqual(labels['nvidia.com/gpu.product'], 'Tesla-P40')
        self.assertEqual(labels['example.edu/keep'], 'yes')

    def test_non_host_gpu_and_vfio_workers_get_no_product_label(self):
        absent = make_node('uid-v', '10.0.0.2', {'example.edu/keep': 'yes'})
        existing = make_node('uid-w', '10.0.0.5', {'nvidia.com/gpu.product': 'Tesla-P40'})
        kubectl = Recorder([absent, existing])
        applied = platform.node_labels(kubectl, receipt([absent, existing]), [
            probe('10.0.0.2', [], gpu=False, direct=False),
            probe('10.0.0.5', [], gpu=False, direct=True),
        ])
        patches = dict(kubectl.patches())
        labels = patches['node-uid-v'][2]['value']
        self.assertNotIn('nvidia.com/gpu.product', labels)
        self.assertNotIn('labweaver.io/gpu-node', labels)
        self.assertNotIn('labweaver.io/egress-direct', labels)
        self.assertEqual(labels['example.edu/keep'], 'yes')
        self.assertEqual(patches['node-uid-w'][2]['value']['nvidia.com/gpu.product'], 'Tesla-P40')
        self.assertNotIn('labweaver.io/gpu-node', patches['node-uid-w'][2]['value'])
        self.assertEqual([item['gpuNode'] for item in applied], [False, False])

    def test_retained_uid_precondition_is_still_enforced(self):
        node = make_node('uid-c', '10.0.0.3')
        kubectl = Recorder([node])
        with self.assertRaisesRegex(ValueError, 'retained UID'):
            platform.node_labels(kubectl, {'retainedObjects': [{'kind': 'Node', 'uid': 'other'}]},
                                 [probe('10.0.0.3', ['Tesla P40'])])
        self.assertEqual(kubectl.patches(), [])


if __name__ == '__main__':
    unittest.main()
