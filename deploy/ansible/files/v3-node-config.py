#!/usr/bin/env python3
"""Reconcile LabWeaver runtime and registry settings without replacing the CRI."""
import base64
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
try:
    import tomllib
except ModuleNotFoundError:  # Ubuntu 22.04 retains Python 3.10.
    import toml as tomllib

action = sys.argv[1]
# Registry actions name the deployment-site Harbor host explicitly:
#   crio-registry|containerd-registry <registry> <mirrors-json>; verify-registry-proxy <service> <registry>
HOST = sys.argv[3] if action == 'verify-registry-proxy' else sys.argv[2] if action in ('crio-registry', 'containerd-registry') else None
if HOST is not None and not re.fullmatch(r'[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+', HOST):
    raise SystemExit('registry must be a lowercase DNS hostname')

def write(path, content, mode=0o600):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.exists() and path.read_text() == content:
        return False
    temporary = path.with_suffix(path.suffix + '.lw-tmp')
    fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, mode)
    with os.fdopen(fd, 'w') as stream:
        stream.write(content)
    os.chmod(temporary, mode)
    temporary.replace(path)
    return True


MIRROR_MARKER = '# Managed by LabWeaver v3 registry mirrors\n'


def public_registry_mirrors(service, mirrors, etc=Path('/etc')):
    if service == 'containerd':
        root = etc / 'containerd/certs.d'
        changed = False
        for host, urls in sorted(mirrors.items()):
            # An explicit server must use the real Docker Hub v2 endpoint;
            # containerd only normalizes docker.io when server is omitted.
            upstream = 'registry-1.docker.io' if host == 'docker.io' else host
            text = MIRROR_MARKER + f'server = "https://{upstream}"\n'
            for url in urls:
                text += f'\n[host.{json.dumps(url)}]\ncapabilities = ["pull", "resolve"]\n'
            changed |= write(root / host / 'hosts.toml', text, 0o644)
        for path in root.glob('*/hosts.toml'):
            if path.parent.name not in mirrors and path.read_text().startswith(MIRROR_MARKER):
                path.unlink()
                changed = True
        return changed
    path = etc / 'containers/registries.conf.d/99-labweaver-v3-mirrors.conf'
    if mirrors:
        text = MIRROR_MARKER
        for host, urls in sorted(mirrors.items()):
            text += f'\n[[registry]]\nlocation = {json.dumps(host)}\n'
            for url in urls:
                text += f'\n[[registry.mirror]]\nlocation = {json.dumps(url.removeprefix("https://"))}\n'
        return write(path, text, 0o644)
    if path.exists() and path.read_text().startswith(MIRROR_MARKER):
        path.unlink()
        return True
    return False


def registry_proxy(service):
    configured = dict(item.split('=', 1) for item in shlex.split(subprocess.check_output(['systemctl', 'show', service, '--property=Environment', '--value'], text=True)) if '=' in item)
    pid = subprocess.check_output(['systemctl', 'show', service, '--property=MainPID', '--value'], text=True).strip()
    running = dict(item.split('=', 1) for item in Path('/proc/' + pid + '/environ').read_text().split('\0') if '=' in item)
    lines = []
    activate = False
    for key in ('NO_PROXY', 'no_proxy'):
        previous = configured.get(key, running.get(key, ''))
        value = previous if HOST in previous.split(',') else previous + (',' if previous else '') + HOST
        lines.append(key + '=' + json.dumps(value))
        activate |= HOST not in running.get(key, '').split(',')
    environment_file = '/etc/labweaver/' + service + '-registry-proxy.env'
    changed = write(environment_file, '\n'.join(lines) + '\n', 0o644)
    changed |= write('/etc/systemd/system/' + service + '.service.d/zz-labweaver-v3-registry-proxy.conf', '[Service]\nEnvironmentFile=' + environment_file + '\n', 0o644)
    old = Path('/etc/systemd/system/' + service + '.service.d/99-labweaver-v3-registry-proxy.conf')
    if old.exists():
        if not old.read_text().startswith('[Service]\nEnvironment='):
            raise SystemExit('STOP: prior bootstrap proxy drop-in was externally changed')
        old.unlink()
        changed = True
    if service == 'crio':
        changed |= write('/etc/systemd/system/crio.service.d/99-labweaver-v3-killmode.conf', '[Service]\nKillMode=process\n', 0o644)
    return changed or activate

if action == 'verify-registry-proxy':
    service = sys.argv[2]
    if service not in ('crio', 'containerd'):
        raise SystemExit('unsupported CRI service')
    pid = subprocess.check_output(['systemctl', 'show', service, '--property=MainPID', '--value'], text=True).strip()
    active = dict(item.split('=', 1) for item in Path('/proc/' + pid + '/environ').read_text().split('\0') if '=' in item)
    if not all(HOST in active.get(key, '').split(',') for key in ('NO_PROXY', 'no_proxy')):
        raise SystemExit('STOP: active CRI environment still lacks the Harbor bypass')
    print(json.dumps({key: active[key] for key in ('NO_PROXY', 'no_proxy')}))
elif action in ('runtime', 'verify-runtime'):
    # `runtime` is the single writer of the managed drop-in and the runsc
    # shim config. The shim config intentionally stays empty: the gVisor GPU
    # proxy (nvproxy) fails on the P40 and GPU tasks are refused (409), while
    # GPU containers (runc) and GPU VMs (KubeVirt) never use this handler.
    runsc_config = '/etc/containerd/runsc-labweaver.toml'
    runsc_content = '[runsc_config]\n'
    config_file = Path('/etc/containerd/config.toml')
    effective = tomllib.loads(subprocess.check_output(['containerd', 'config', 'dump'], text=True))
    if effective.get('version') != 4:
        raise SystemExit('expected existing containerd v2 config version 4; do not replace CRI')
    plugin = effective['plugins']['io.containerd.cri.v1.runtime']['containerd']
    if plugin['default_runtime_name'] in ('labweaver-task', 'labweaver-user', 'labweaver-privileged'):
        raise SystemExit('LabWeaver handlers must not become the default host runtime')
    if action == 'verify-runtime':
        runtimes = plugin['runtimes']
        task = runtimes['labweaver-task']
        if task['runtime_type'] != 'io.containerd.runsc.v1' or task.get('options', {}).get('TypeUrl') != 'io.containerd.runsc.v1.options' or task.get('options', {}).get('ConfigPath') != runsc_config:
            raise SystemExit('labweaver-task handler mismatch')
        for name, privileged in (('labweaver-user', False), ('labweaver-privileged', True)):
            handler = runtimes[name]
            if handler['runtime_type'] != 'io.containerd.runc.v2' or handler.get('options', {}).get('SystemdCgroup') is not True or handler.get('privileged_without_host_devices') is not privileged:
                raise SystemExit(name + ' handler mismatch')
        if Path(runsc_config).read_text() != runsc_content:
            raise SystemExit('runsc shim configuration mismatch')
        if effective['plugins']['io.containerd.cri.v1.images']['registry']['config_path'] != '/etc/containerd/certs.d':
            raise SystemExit('registry config_path mismatch')
        raise SystemExit(0)
    # Never rewrite existing handler/default/CNI configuration. Add a single TOML import.
    text = config_file.read_text()
    parsed = tomllib.loads(text)
    dropin = '/etc/containerd/labweaver-v3.toml'
    imports = parsed.get('imports', [])
    changed = False
    if dropin not in imports:
        imports.append(dropin)
        line = 'imports = ' + json.dumps(imports)
        if 'imports' in parsed:
            text, count = re.subn(r'(?ms)^imports\s*=\s*\[.*?\]', line, text, count=1)
            if count != 1:
                raise SystemExit('unsupported imports syntax; require operator repair')
        else:
            text = line + '\n' + text
        tomllib.loads(text)
        changed |= write(config_file, text, 0o644)
    runc = "runtime_type = 'io.containerd.runc.v2'\nsandboxer = 'podsandbox'\n"
    prefix = "[plugins.'io.containerd.cri.v1.runtime'.containerd.runtimes."
    override = (prefix + "labweaver-task]\nruntime_type = 'io.containerd.runsc.v1'\nsandboxer = 'podsandbox'\n"
                + prefix + "labweaver-task.options]\nTypeUrl = 'io.containerd.runsc.v1.options'\nConfigPath = '" + runsc_config + "'\n"
                + prefix + "labweaver-user]\n" + runc + "privileged_without_host_devices = false\n"
                + prefix + "labweaver-user.options]\nSystemdCgroup = true\n"
                + prefix + "labweaver-privileged]\n" + runc + "privileged_without_host_devices = true\n"
                + prefix + "labweaver-privileged.options]\nSystemdCgroup = true\n"
                + "[plugins.'io.containerd.cri.v1.images'.registry]\nconfig_path = '/etc/containerd/certs.d'\n")
    tomllib.loads(override)
    existing_path = effective['plugins']['io.containerd.cri.v1.images'].get('registry', {}).get('config_path', '')
    if existing_path not in ('', '/etc/containerd/certs.d'):
        raise SystemExit('unreviewed registry config_path; do not replace it')
    changed |= write(runsc_config, runsc_content, 0o644)
    changed |= write(dropin, override, 0o644)
    print('changed' if changed else 'unchanged')
else:
    robot = json.loads(Path('/var/tmp/lw-v3-registry.json').read_text())
    auth = base64.b64encode((robot['username'] + ':' + robot['password']).encode()).decode()
    ca = Path('/var/tmp/lw-v3-harbor-ca.crt').read_text()
    changed = registry_proxy('containerd' if action == 'containerd-registry' else 'crio')
    if action == 'containerd-registry':
        directory = Path('/etc/containerd/certs.d') / HOST
        changed |= write(directory / 'ca.crt', ca, 0o644)
        changed |= write(directory / 'hosts.toml', 'server = "https://' + HOST + '"\n[host."https://' + HOST + '"]\ncapabilities = ["pull", "resolve"]\nca = "' + str(directory / 'ca.crt') + '"\n[host."https://' + HOST + '".header]\nauthorization = ["Basic ' + auth + '"]\n')
    elif action == 'crio-registry':
        changed |= write('/etc/containers/certs.d/' + HOST + '/ca.crt', ca, 0o644)
        changed |= write('/etc/containers/registries.conf.d/99-labweaver-v3.conf', '[[registry]]\nlocation = "' + HOST + '"\ninsecure = false\n', 0o644)
        effective = tomllib.loads(subprocess.check_output(['crio', 'config'], text=True))
        current = effective.get('crio', {}).get('image', {}).get('global_auth_file') or '/var/lib/kubelet/config.json'
        existing = json.loads(Path(current).read_text()) if Path(current).is_file() else {}
        existing.setdefault('auths', {})[HOST] = {'auth': auth}
        changed |= write('/etc/crio/labweaver-auth.json', json.dumps(existing))
        changed |= write('/etc/crio/crio.conf.d/99-labweaver-v3-registry.conf', '[crio.image]\nglobal_auth_file = "/etc/crio/labweaver-auth.json"\n', 0o644)
    else:
        raise SystemExit('unsupported node configuration action')
    changed |= public_registry_mirrors('containerd' if action == 'containerd-registry' else 'crio', json.loads(sys.argv[3]))
    print('changed' if changed else 'unchanged')
