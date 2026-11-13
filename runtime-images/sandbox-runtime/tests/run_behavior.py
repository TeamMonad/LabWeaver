#!/usr/bin/env python3
"""Run the local runtime-only suite (no cluster mutations).

usage: run_behavior.py <workload image> <toolbox image>

The toolbox is installed into a Docker volume by its own `install-toolbox` init command and
mounted read-only at /opt/labweaver, exactly like the Pod's emptyDir.
"""
from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import subprocess
import sys
import time
import uuid

image, toolbox = sys.argv[1], sys.argv[2]
test = Path(__file__).with_name("behavior.py").resolve()
RUNTIME = "/opt/labweaver/bin/lw-runtime"
SECRET = "s3cr3t-behavior-value"
FOUR_CAPS = ["--cap-drop=ALL", "--cap-add=SETUID", "--cap-add=SETGID", "--cap-add=KILL", "--cap-add=CHOWN",
             "--security-opt=no-new-privileges:true"]
SUDO_CAPS = ["--cap-drop=ALL"] + [f"--cap-add={cap}" for cap in (
    "AUDIT_WRITE", "CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID", "KILL", "SETGID", "SETUID",
    "SETPCAP", "SETFCAP", "SYS_CHROOT", "NET_BIND_SERVICE")]
CREATED = []


def command(*args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def expiry(seconds):
    return (datetime.now(timezone.utc) + timedelta(seconds=seconds)).isoformat().replace("+00:00", "Z")


def volume(prefix):
    name = prefix + uuid.uuid4().hex[:12]
    command("docker", "volume", "create", "--label", "labweaver.io/test=sandbox-runtime", name, stdout=subprocess.DEVNULL)
    CREATED.append(("volume", name))
    return name


tools = volume("lw-runtime-toolbox-")
command("docker", "run", "--rm", "--mount", f"type=volume,src={tools},dst=/toolbox", toolbox,
        RUNTIME, "install-toolbox", "/toolbox")
secrets = volume("lw-runtime-env-")
# Root-owned 0400 like the projected Secret; the value never appears in argv.
command("docker", "run", "--rm", "-i", "--mount", f"type=volume,src={secrets},dst=/env", "--entrypoint", "/bin/sh",
        image, "-c", "cat > /env/env.json && chmod 0400 /env/env.json",
        input=json.dumps({"A": "1", "TOKEN": SECRET}).encode())


def create(seconds, workload=image, sudo=False, docker_mode="none", extra=()):
    name = "lw-runtime-test-" + uuid.uuid4().hex[:12]
    caps = SUDO_CAPS if sudo else FOUR_CAPS
    command("docker", "run", "--detach", "--name", name, "--label", "labweaver.io/test=sandbox-runtime", *caps, *extra,
            "--env", "LW_POD_UID=" + str(uuid.uuid4()), "--env", "LW_MAX_EXPIRES_AT=" + expiry(seconds),
            "--env", "LW_SUDO=" + str(sudo).lower(), "--env", "LW_DOCKER_MODE=" + docker_mode,
            "--mount", f"type=volume,src={tools},dst=/opt/labweaver,readonly",
            "--mount", f"type=volume,src={secrets},dst=/run/labweaver/env,readonly",
            "--mount", f"type=bind,src={test},dst=/opt/runtime-behavior.py,readonly",
            workload, RUNTIME, "serve", stdout=subprocess.DEVNULL)
    CREATED.append(("container", name))
    return name


def ready(name):
    for _ in range(200):
        if subprocess.run(["docker", "exec", name, "test", "-S", "/run/labweaver/control.sock"]).returncode == 0:
            return
        time.sleep(.05)
    command("docker", "logs", name)
    raise RuntimeError("runtime socket did not become ready")


def logs(name):
    result = subprocess.run(["docker", "logs", name], capture_output=True, check=True)
    return result.stdout + result.stderr


def finish(name):
    output = logs(name)
    sys.stdout.write(output.decode(errors="replace"))
    assert SECRET.encode() not in output, "secret value appeared in runtime logs"
    command("docker", "rm", "--force", name, stdout=subprocess.DEVNULL)
    CREATED.remove(("container", name))


def selftest(workload, *extra):
    result = subprocess.run(["docker", "run", "--rm", *extra, "--mount", f"type=volume,src={tools},dst=/opt/labweaver,readonly",
                             workload, RUNTIME, "selftest"], check=True, capture_output=True, text=True)
    report = json.loads(result.stdout)
    print(f"SELFTEST {workload}: {result.stdout.strip()}", flush=True)
    return report


def runtime_request(name, body):
    result = subprocess.run(["docker", "exec", "-i", name, RUNTIME, "request"], input=json.dumps(body).encode() + b"\n",
                            capture_output=True, check=True)
    response = json.loads(result.stdout.split(b"\n", 1)[0])
    assert response["ok"], response
    return response["result"]


try:
    report = selftest(image)
    assert report["uid"] == 1000 and report["tmux"] == "ok", report
    name = create(600)
    try:
        ready(name)
        command("docker", "exec", name, "python", "/opt/runtime-behavior.py", "normal")
        command("docker", "restart", "--time", "0", name, stdout=subprocess.DEVNULL)
        ready(name)
        command("docker", "exec", name, "python", "/opt/runtime-behavior.py", "restart")
    finally:
        finish(name)
    name = create(600, sudo=True)
    try:
        ready(name)
        command("docker", "exec", name, "python", "/opt/runtime-behavior.py", "sudo")
    finally:
        finish(name)
    name = create(8)
    try:
        ready(name)
        command("docker", "exec", name, "python", "/opt/runtime-behavior.py", "lifetime")
    finally:
        finish(name)

    # Image without bash, sudo or a UID1000 account: toolbox shell and appended account.
    alpine = "docker.io/library/alpine:3.21"
    report = selftest(alpine)
    assert (report["shell"], report["sudo"], report["docker"], report["user"]) == \
        ("toolbox", "unavailable", "unavailable", "sandbox"), report
    name = create(600, workload=alpine)
    try:
        ready(name)
        identifier = str(uuid.uuid4())
        runtime_request(name, {"op": "start", "executionId": identifier,
                               "shell": 'printf "%s|%s|%s|%s" "$(cat /etc/alpine-release)" "$SHELL" "$HOME" "$(id -u)"'})
        for _ in range(200):
            result = runtime_request(name, {"op": "status", "executionId": identifier})
            if result["state"] not in ("queued", "running"):
                break
            time.sleep(.05)
        assert result["state"] == "succeeded", result
        release, shell, home, uid = result["stdout"]["text"].split("|")
        assert release.startswith("3.21.") and shell == "/opt/labweaver/bin/bash" and home == "/home/sandbox" and uid == "1000", result
        print(f"PASS alpine:3.21 toolbox bash, appended sandbox account, release {release}", flush=True)
    finally:
        finish(name)
    name = create(600, workload=alpine, sudo=True)
    try:
        status = subprocess.run(["docker", "wait", name], check=True, capture_output=True, text=True, timeout=30)
        assert status.stdout.strip() == "1" and b"sudo_unavailable" in logs(name), status
        print("PASS LW_SUDO=true without setuid sudo exits with sudo_unavailable", flush=True)
    finally:
        finish(name)

    command(sys.executable, str(Path(__file__).with_name("run_grade_behavior.py")), image, tools)
finally:
    for kind, name in reversed(CREATED):
        subprocess.run(["docker", kind, "rm", "--force", name] if kind == "volume" else ["docker", "rm", "--force", name],
                       stdout=subprocess.DEVNULL)
print("ALL local runtime behavior checks passed (Docker/runc, NOT gVisor, user-namespace or cluster acceptance)")
