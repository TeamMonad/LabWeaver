"""Offline checks for the public seed client. No portal, credentials or cluster required."""
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cluster_seed as seed
from cluster_site import ROOT, Site


class SeedTests(unittest.TestCase):
    def test_portal_must_be_the_exact_target_stage_not_a_prefix(self):
        site = Site(yaml.safe_load((ROOT / 'deploy/site.example.yaml').read_text()))
        origin = site.portal_url('dev')
        for wrong in (origin + '/', origin + '?x', origin + '.example.org', origin.replace('https:', 'http:'),
                      site.portal_url('test'), site.portal_url('prod')):
            with self.assertRaises(seed.SeedError):
                seed.portal(site, 'dev', wrong)

    def test_reject_public_or_symlinked_credential_files(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / 'token'
            path.write_bytes(b'lwpat_test_only\n')
            path.chmod(0o644)
            with self.assertRaises(seed.SeedError):
                seed.read_pat(path)
            path.chmod(0o600)
            link = path.with_suffix('.link')
            link.symlink_to(path)
            with self.assertRaises(OSError):
                seed.read_pat(link)

    def test_grader_must_be_the_ready_platform_builtin_at_the_site_registry(self):
        name = 'grader-reference'
        registry = 'registry.example.org'
        image = {'kind': 'container', 'status': 'ready', 'projectId': None,
                 'source': {'builtin': {'name': name}}, 'digest': f'{registry}/labweaver/{name}@sha256:' + 'a' * 64}
        others = [{**image, 'projectId': 'private'}, {**image, 'status': 'disabled'},
                  {**image, 'name': name, 'source': {'upload': {}}}]
        self.assertIs(seed.builtin([*others, image], name, registry), image)
        for invalid in (others, [image, image], [{**image, 'digest': 'sha256:' + 'a' * 64}],
                        [{**image, 'digest': image['digest'].replace(registry, 'elsewhere.example.org')}]):
            with self.assertRaises(seed.SeedError):
                seed.builtin(invalid, name, registry)

    def test_never_reuse_a_private_or_redirected_billing_project(self):
        body = {'name': 'course', 'description': 'seed marker'}
        pid = '019640db-5387-7f24-83d4-c0c984192638'
        project = {**body, 'id': pid, 'billingProjectId': pid, 'hidden': False, 'organizationId': None}
        for changed in ({'description': 'user content'}, {'billingProjectId': 'other'}, {'hidden': True}):
            with self.assertRaises(seed.SeedError):
                seed.check_project({**project, **changed}, body)

    def test_immutable_release_cannot_silently_change_grader_or_submission_language(self):
        args = ('019640db-5387-7f24-83d4-c0c984192638', 'registry.example.org/grader@sha256:' + 'a' * 64,
                '2028-02-29T14:05:04.003Z')
        cpp = seed.exercise('C++', *args)
        for changed in (seed.exercise('C', *args), {**cpp, 'grader': {**cpp['grader'], 'image': 'untrusted'}}):
            with self.assertRaises(seed.SeedError):
                seed.check_content(changed, cpp, 'exercise')
        self.assertEqual(cpp['dueAt'], '2029-02-28T14:05:04.003Z')

    def test_run_both_compilers_and_check_the_example_artifact(self):
        with tempfile.TemporaryDirectory() as work:
            output = subprocess.check_output(['sh', '-c', seed.SUM_TASK], cwd=work, timeout=15)
            self.assertEqual(output, (Path(work) / 'sums.txt').read_bytes())
            self.assertEqual(output.splitlines(), [b'sum-c: -7 + 5 = -2', b'sum-cpp: -7 + 5 = -2'])
            for program in ('sum-c', 'sum-cpp'):
                total = subprocess.check_output(['./' + program], cwd=work, input=b'2147483647 2\n', timeout=2)
                self.assertEqual(total, b'2147483649\n')


if __name__ == '__main__':
    unittest.main()
