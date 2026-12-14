#!/usr/bin/env python3
"""Build an unapproved routing disk in a libguestfs appliance, never on the host."""
import argparse
import hashlib
from pathlib import Path
import shutil
import subprocess
import tempfile

# ubuntu-24.04-v1 qcow2, as pinned by deploy/versions.lock.yml. The output
# digest is different and must be reviewed and approved independently.
BASE = 'ffe6203da54deeb6db5d2a98a83f9ec8e55f149d3f7ba622e1abe5fa966ee3d6'
HERE = Path(__file__).resolve().parent


def sha256(file):
    # Python 3.10 on the offline Ubuntu builder predates hashlib.file_digest.
    digest = hashlib.sha256()
    buffer = memoryview(bytearray(1024 * 1024))
    with file.open('rb') as f:
        while size := f.readinto(buffer):
            digest.update(buffer[:size])
    return digest.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('base', type=Path)
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    if args.output.exists() or args.output.is_symlink():
        parser.error('refusing to replace an existing disk')
    with tempfile.TemporaryDirectory(dir=args.output.parent) as stage:
        disk = Path(stage) / 'managed.qcow2'
        shutil.copyfile(args.base, disk)
        if sha256(disk) != BASE:
            parser.error('the input is not the pinned Ubuntu base')
        subprocess.run([
            'virt-customize', '--no-network', '--format', 'qcow2', '-a', disk,
            '--mkdir', '/etc/lw-routing',
            '--upload', f'{HERE.parent / "probe-allowlist"}:/usr/local/bin/lw-routing-shell',
            '--upload', f'{HERE / "route-helper"}:/usr/local/bin/lw-routing-helper',
            '--run', HERE / 'provision.sh',
        ], check=True)
        args.output.hardlink_to(disk)
        print('imageSha256:', sha256(disk))


if __name__ == '__main__':
    main()
