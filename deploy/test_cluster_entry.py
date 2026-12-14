"""Offline safety checks for the shared hostNetwork entry."""
import sys
import unittest
from pathlib import Path

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cluster_entry as entry
from cluster_site import ROOT, Site


class EntryTests(unittest.TestCase):
    def setUp(self):
        self.site = Site(yaml.safe_load((ROOT / 'deploy/site.example.yaml').read_text()))
        self.source = self.site.local_node['address']
        self.vips = {'dev': '198.51.100.141', 'test': '198.51.100.142', 'prod': '198.51.100.143',
                     'keycloak': '198.51.100.144'}
        legacy = entry.template(self.site, self.vips, self.source, ()).replace(' source ' + self.source, '')
        self.cm = {'metadata': {'uid': 'retained', 'resourceVersion': '91'}, 'data': {'haproxy.cfg': legacy}}

    def transition(self, stage, requested, action='entry-switch', approved=None):
        return entry.plan(self.cm, self.site, self.vips, self.source, stage, action, requested,
                          approved or entry.revision(self.cm))

    def test_one_stage_at_a_time_preserves_legacy_keycloak_and_fallback(self):
        previous = self.cm['data']['haproxy.cfg']
        self.assertIn('198.51.100.144:443 send-proxy-v2\n', previous)
        current, probes, dev = self.transition('dev', None, 'entry-prepare')
        self.assertEqual((current, probes), ([], ['dev']))
        self.assertEqual(self.transition('dev', ['dev'])[2], dev)
        self.assertEqual(dev, previous.replace('server gateway 198.51.100.140:443',
                         'server gateway 198.51.100.141:443 send-proxy-v2 source ' + self.source, 1))
        self.cm['data']['haproxy.cfg'] = dev
        current, probes, test = self.transition('test', ['dev', 'test'], 'entry-check')
        self.assertEqual((current, probes), (['dev'], ['dev', 'test']))
        self.assertNotIn('198.51.100.143:443', test)
        self.cm['data']['haproxy.cfg'] = test
        self.assertEqual(self.transition('test', ['dev'])[2], dev)
        self.cm['data']['haproxy.cfg'] = dev
        self.assertEqual(self.transition('dev', [])[2], previous)

    def test_no_implicit_or_wrong_stage_cutover(self):
        for stage, selected in [('dev', None), ('test', ['dev']), ('prod', ['dev', 'test', 'prod']),
                                ('dev', ['test']), ('dev', ['dev', 'prod']), ('dev', ['dev', 'dev'])]:
            with self.assertRaises(ValueError):
                self.transition(stage, selected)
        self.cm['data']['haproxy.cfg'] = self.transition('dev', ['dev'])[2]
        with self.assertRaises(ValueError):
            self.transition('test', [])
        with self.assertRaises(ValueError):
            self.transition('prod', ['dev'], 'entry-prepare')

    def test_check_must_not_report_success_without_probing_the_requested_portal(self):
        with self.assertRaises(ValueError):
            self.transition('dev', [], 'entry-check')
        self.cm['data']['haproxy.cfg'] = self.transition('dev', ['dev'])[2]
        with self.assertRaises(ValueError):
            self.transition('test', ['dev'], 'entry-check')
        self.assertEqual(self.transition('test', ['dev', 'test'], 'entry-check')[1], ['dev', 'test'])

    def test_drift_and_stale_approvals_block_even_preparation(self):
        approved = entry.revision(self.cm)
        for stale in ('other:91:', 'retained:90:', 'retained:91:000'):
            with self.assertRaises(ValueError):
                self.transition('dev', [], 'entry-prepare', stale + approved.split(':')[-1])
        initial = self.cm['data']['haproxy.cfg']
        for old, new in [('0.0.0.0:443', '0.0.0.0:443 accept-proxy'),
                         ('198.51.100.144:443', '198.51.100.143:443'),
                         ('198.51.100.140:443', '198.51.100.140:443 send-proxy-v2')]:
            self.cm['data']['haproxy.cfg'] = initial.replace(old, new)
            with self.assertRaises(ValueError):
                self.transition('dev', [], 'entry-prepare')
        self.cm['metadata']['annotations'] = {entry.RELOADED: entry.digest(initial)}
        self.cm['data']['haproxy.cfg'] = initial + '# changed independently\n'
        with self.assertRaises(ValueError):
            self.transition('dev', [], 'entry-prepare')


if __name__ == '__main__':
    unittest.main()
