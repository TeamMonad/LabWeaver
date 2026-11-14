#!/usr/bin/env python3
"""Generate the Localhost seccomp profile labweaver/user-nested.json.

Input is the checksum-verified moby/profiles default.json (Docker format with
per-rule includes/excludes). containerd loads Localhost profiles straight into
the OCI LinuxSeccomp type, which has no includes/excludes, so the conditions are
resolved here for amd64, the given kernel and the rootless user-runtime
capability set. The nested-namespace syscalls are then removed from every
resolved rule and appended once as an unconditional allow, so libseccomp never
sees two actions for the same syscall.

Usage: v3-seccomp-user-nested.py <moby-default.json> <output.json> <kernel-release>
"""
import json
import os
import sys

# Bounding set of the rootless-Docker user container (plan M3.2).
CAPABILITIES = {'CAP_' + name for name in (
    'AUDIT_WRITE', 'CHOWN', 'DAC_OVERRIDE', 'FOWNER', 'FSETID', 'KILL', 'SETGID',
    'SETUID', 'SETPCAP', 'SETFCAP', 'SYS_CHROOT', 'NET_BIND_SERVICE')}
# Nested runc (rootless Docker) inside the Pod user namespace needs these. moby only
# allows the second line under a CAP_SYS_ADMIN `includes` clause, which a Pod without
# SYS_ADMIN never satisfies; the kernel still checks the capabilities against the Pod
# user namespace, so this does not grant anything over host-owned resources.
NESTED = ('unshare', 'setns', 'mount', 'umount2', 'pivot_root', 'keyctl',
          'add_key', 'request_key', 'clone', 'clone3',
          'sethostname', 'setdomainname', 'fsopen', 'fsconfig', 'fsmount', 'fspick',
          'move_mount', 'open_tree', 'mount_setattr', 'umount')
ARCH = 'amd64'
ARCHITECTURES = ['SCMP_ARCH_X86_64', 'SCMP_ARCH_X86', 'SCMP_ARCH_X32']
OCI_RULE_KEYS = ('names', 'action', 'errnoRet', 'args')


def kernel_tuple(release):
    parts = []
    for piece in release.split('-', 1)[0].split('.')[:2]:
        parts.append(int(piece))
    return tuple(parts)


def applies(rule, kernel):
    includes = rule.get('includes') or {}
    excludes = rule.get('excludes') or {}
    unknown = (set(includes) | set(excludes)) - {'arches', 'caps', 'minKernel'}
    if unknown:
        raise SystemExit('unsupported seccomp rule condition: ' + ', '.join(sorted(unknown)))
    if includes.get('arches') and ARCH not in includes['arches']:
        return False
    if includes.get('caps') and not set(includes['caps']) <= CAPABILITIES:
        return False
    if includes.get('minKernel') and kernel < kernel_tuple(includes['minKernel']):
        return False
    if ARCH in excludes.get('arches', []):
        return False
    if CAPABILITIES & set(excludes.get('caps', [])):
        return False
    if excludes.get('minKernel') and kernel >= kernel_tuple(excludes['minKernel']):
        return False
    return True


def main():
    source, output, release = sys.argv[1:4]
    profile = json.loads(open(source, encoding='utf-8').read())
    kernel = kernel_tuple(release)
    syscalls = []
    for rule in profile['syscalls']:
        if not applies(rule, kernel):
            continue
        names = [name for name in rule['names'] if name not in NESTED]
        if not names:
            continue
        resolved = {key: rule[key] for key in OCI_RULE_KEYS if key in rule and key != 'names'}
        resolved['names'] = names
        syscalls.append(resolved)
    syscalls.append({'names': list(NESTED), 'action': 'SCMP_ACT_ALLOW'})
    result = {'defaultAction': profile['defaultAction'], 'architectures': ARCHITECTURES, 'syscalls': syscalls}
    if 'defaultErrnoRet' in profile:
        result['defaultErrnoRet'] = profile['defaultErrnoRet']
    temporary = output + '.tmp'
    with open(temporary, 'w', encoding='utf-8') as stream:
        json.dump(result, stream, indent=1, sort_keys=True)
        stream.write('\n')
    os.chmod(temporary, 0o644)
    os.replace(temporary, output)


main()
