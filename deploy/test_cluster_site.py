"""Offline deployment-site checks for reserved attached-network CIDRs."""
from pathlib import Path
import sys
import unittest

import yaml

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from cluster_site import ROOT, Site, SiteError


def example():
    return yaml.safe_load((ROOT / 'deploy/site.example.yaml').read_text())


class ReservedCidrs(unittest.TestCase):
    def site(self, reserved):
        config = example()
        config['site']['reservedCidrs'] = reserved
        return Site(config)

    def test_reserved_cidrs_default_empty_and_are_normalized(self):
        self.assertEqual(Site(example()).reserved_cidrs, [])
        site = self.site(['198.51.100.0/24', '198.51.101.0/25'])
        self.assertEqual(site.reserved_cidrs, ['198.51.100.0/24', '198.51.101.0/25'])

    def test_noncanonical_or_overlapping_reserved_cidrs_are_rejected(self):
        for reserved in (['198.51.100.1/24'],
                         ['198.51.100.0/24', '198.51.100.128/25'],
                         ['198.51.100.0/23', '198.51.101.0/24'],
                         '198.51.100.0/24'):
            with self.subTest(reserved=reserved), self.assertRaises(SiteError):
                self.site(reserved)

    def test_reserved_cidrs_must_not_overlap_access_network(self):
        # site.example.yaml dev accessNetwork is 172.16.192.0/18.
        with self.assertRaises(SiteError):
            self.site(['172.16.200.0/24'])


if __name__ == '__main__':
    unittest.main()
