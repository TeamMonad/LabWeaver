#!/usr/bin/env python3
"""Only the Resource-created, offline routing verifier may use this entrypoint."""
import ipaddress
import json
import os
from pathlib import Path
import subprocess
import time
import uuid


class MissingEvidence(Exception):
    pass


def observation(payload, resource_id):
    # Compare whole records: partial messages, errors, extra output or an SSH
    # endpoint without the image's forced command are not a negative grade.
    if payload == f'lw-route-v1 {resource_id} present\n'.encode('ascii'):
        return True
    if payload == f'lw-route-v1 {resource_id} absent\n'.encode('ascii'):
        return False
    raise MissingEvidence


def collect():
    # The immutable verifier mount pins a single launcher IP and Ed25519
    # host identity. No caller input, environment setting or DNS chooses it.
    known = Path('/run/lw-proof/known_hosts').read_text(encoding='ascii')
    address, algorithm, _ = known.split()
    host = str(ipaddress.IPv4Address(address))
    if algorithm != 'ssh-ed25519' or address != host:
        raise MissingEvidence
    resource = str(uuid.UUID(os.environ['LW_PROBE_VM']))
    expires = int(os.environ['LW_PROBE_EXPIRES'])
    if time.time() >= expires:
        raise MissingEvidence
    command = [
        '/usr/bin/ssh', '-F', '/dev/null', '-T', '-4', '-p', '22', '-l', 'lw-probe',
        '-oBatchMode=yes', '-oIdentitiesOnly=yes', '-oIdentityAgent=none',
        '-oStrictHostKeyChecking=yes', '-oCheckHostIP=yes', '-oUpdateHostKeys=no',
        '-oHostKeyAlgorithms=ssh-ed25519', '-oPreferredAuthentications=publickey',
        '-oClearAllForwardings=yes', '-oForwardAgent=no', '-oPermitLocalCommand=no',
        '-oConnectionAttempts=1', '-oConnectTimeout=8',
        '-oGlobalKnownHostsFile=/dev/null', '-oUserKnownHostsFile=/run/lw-proof/known_hosts',
        '-i', '/run/lw-proof/id_ed25519', '-oCertificateFile=/run/lw-proof/id_ed25519-cert.pub',
        '--', host, 'lw-route-v1',
    ]
    with subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, env={'LC_ALL': 'C'}) as process:
        try:
            # Wait before reading; an oversized response fills the pipe and
            # times out rather than allocating memory controlled by a guest.
            if process.wait(timeout=15) != 0:
                raise MissingEvidence
            present = observation(process.stdout.read(128), resource)
        finally:
            if process.poll() is None:
                process.kill()
    now = int(time.time())
    if now >= expires:
        raise MissingEvidence
    return {
        'resourceId': resource,
        'vmiUid': str(uuid.UUID(os.environ['LW_PROBE_VMI'])),
        'generation': int(os.environ['LW_PROBE_GENERATION']),
        'taskId': str(uuid.UUID(os.environ['LW_PROBE_TASK'])),
        'podUid': str(uuid.UUID(os.environ['LW_POD_UID'])),
        'observedAt': now,
        'route': present,
    }


if __name__ == '__main__':
    try:
        evidence = collect()
        Path('/dev/termination-log').write_text(json.dumps(evidence), encoding='ascii')
    except (KeyError, OSError, ValueError, MissingEvidence, subprocess.TimeoutExpired):
        raise SystemExit(1) from None
