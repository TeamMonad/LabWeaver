#!/usr/bin/env python3
"""Local-only PG17/restic drill: python3 -IB deploy/cluster-pre-barman-drill.py --restic /absolute/path."""
import argparse
import json
import os
from pathlib import Path
import resource
import secrets
import sys
import tempfile
import unittest
from uuid import uuid4

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cluster_pre_barman as guard


class GuardDrill(unittest.TestCase):
    def test_approval_rejects_wrong_site_uid_and_revision_before_connection(self):
        site, uid = str(uuid4()), str(uuid4())
        source = {'metadata': {'uid': uid, 'resourceVersion': '123'}}
        for approval in (guard.Approval(str(uuid4()), uid, '123'), guard.Approval(site, str(uuid4()), '123'),
                         guard.Approval(site, uid, '124')):
            with self.assertRaisesRegex(guard.Stop, 'approved revision mismatch'):
                approval.validate(site, source)

    def test_rejects_host_mount_before_restore(self):
        with tempfile.TemporaryDirectory() as empty:
            cid = guard.run([*guard.DOCKER, 'run', '--rm', '-d', '--pull=never', '--network=none',
                             '--read-only', '--log-driver=none', '--user=postgres', '--memory=256m',
                             '--memory-swap=256m', '--tmpfs=/pg', '-v', empty + ':/outside:ro',
                             '--entrypoint=tail', guard.LOCK['postgresql']['image'], '-f', '/dev/null']).decode().strip()
            try:
                with self.assertRaisesRegex(guard.Stop, 'unsafe restore target'):
                    guard.Isolated(cid).check()
            finally:
                guard.run([*guard.DOCKER, 'rm', '-f', cid])

    def test_roundtrip_and_rejection(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            escrow = root / 'escrow'
            escrow.mkdir(mode=0o700)
            key = escrow / 'key'
            key.write_text(secrets.token_hex(32))
            path = root / 'repository'
            path.mkdir(mode=0o700)
            repo = guard.Repository(path, key, self.restic)
            with self.assertRaises(guard.Stop):
                guard.Repository(escrow, key, self.restic)
            with self.assertRaises(guard.Stop):
                guard.capacity(1 << 60, path)
            approval = guard.Approval(str(uuid4()), str(uuid4()), '123')
            image = guard.LOCK['postgresql']['image']
            with guard.isolated(1, image) as pg:
                guard.run(guard.psql(pg, 'postgres'), b'CREATE ROLE lw_provisioner LOGIN; CREATE DATABASE labweaver OWNER lw_provisioner;')
                guard.run(guard.psql(pg, guard.DB), (guard.ROOT / 'migrations/bootstrap/0001_roles_and_schemas.sql').read_bytes())
                guard.run(guard.psql(pg, guard.DB), b"""
                    SET ROLE lw_platform_owner;
                    CREATE TABLE platform.evidence(id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, value text);
                    INSERT INTO platform.evidence(value) SELECT md5(i::text) FROM generate_series(1,50000) i;
                    REVOKE UPDATE ON platform.evidence FROM lw_platform_runtime;
                    GRANT UPDATE(value) ON platform.evidence TO lw_platform_runtime;
                    RESET ROLE;
                    INSERT INTO experiment.schema_migrations VALUES(1,'lab','fixture','applied','runner','release','catalog',now());
                """)
                # Interrupt an actual PG17 dump after its first block. No valid
                # snapshot may result even though the consumer received bytes.
                interrupted = root / 'interrupted'
                interrupted.mkdir(mode=0o700)
                failed = guard.Repository(interrupted, key, self.restic)
                failed.restic('init')
                with self.assertRaisesRegex(guard.Stop, 'pg_dump interrupted'):
                    failed.archive([*pg.command, 'sh', '-o', 'pipefail', '-c',
                                    'pg_dump -h /pg -U postgres -Fc -Z0 labweaver | head -c 8192'], guard.GIB)
                self.assertFalse(json.loads(failed.restic('snapshots')))
                manifest = guard.capture(pg, approval, repo)
                with self.assertRaisesRegex(guard.Stop, 'never overwrite'):
                    guard.capture(pg, approval, repo)
                # Source changes after the exported snapshot must not reach the restored database.
                guard.run(guard.psql(pg, guard.DB), b'DELETE FROM platform.evidence;')
            # Source was destroyed. Neither a socket supplied by the caller
            # nor PG environment variables can select the destination.
            previous = {key: os.environ.get(key) for key in ('PGHOST', 'PGDATABASE')}
            try:
                os.environ['PGHOST'] = '/nonexistent'
                os.environ['PGDATABASE'] = 'not-labweaver'
                result = guard.verify(repo, approval, manifest, image)
            finally:
                for key, value in previous.items():
                    if value is None:
                        os.environ.pop(key, None)
                    else:
                        os.environ[key] = value
            self.assertGreater(result['bytes'], 8192)
            other = guard.Approval(approval.cluster, approval.uid, '124')
            with self.assertRaisesRegex(guard.Stop, 'manifest does not match approval'):
                guard.verify(repo, other, manifest, image)
            wrong = escrow / 'wrong'
            wrong.write_text(secrets.token_hex(32))
            with self.assertRaisesRegex(guard.Stop, 'command failed'):
                guard.verify(guard.Repository(path, wrong, self.restic), approval, manifest, image)
            pack = max((path / 'data').glob('*/*'), key=lambda p: p.stat().st_size)
            pack.chmod(0o600)
            with pack.open('r+b') as f:
                byte = f.read(1)[0]
                f.seek(0)
                f.write(bytes([byte ^ 1]))
            with self.assertRaisesRegex(guard.Stop, 'command failed'):
                guard.verify(repo, approval, manifest, image)


if __name__ == '__main__':
    os.umask(0o077)
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--restic', type=Path, required=True)
    GuardDrill.restic = parser.parse_args().restic
    unittest.main(argv=[sys.argv[0]], verbosity=2)
