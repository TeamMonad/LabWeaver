#!/usr/bin/env python3
"""Run the local runtime-only suite in the built image (no cluster mutations)."""
from datetime import datetime, timedelta, timezone
from pathlib import Path
import subprocess
import sys
import time
import uuid

image = sys.argv[1] if len(sys.argv) > 1 else "labweaver-python-data:r1"
test = Path(__file__).with_name("behavior.py").resolve()


def command(*args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def expiry(seconds):
    return (datetime.now(timezone.utc) + timedelta(seconds=seconds)).isoformat().replace("+00:00", "Z")


def create(seconds):
    name = "lw-runtime-test-" + uuid.uuid4().hex[:12]
    command("docker", "run", "--detach", "--name", name, "--label", "labweaver.io/test=sandbox-runtime",
            "--cap-drop=ALL", "--cap-add=SETUID", "--cap-add=SETGID", "--cap-add=KILL", "--cap-add=CHOWN",
            "--security-opt=no-new-privileges:true", "--env", "LW_POD_UID=" + str(uuid.uuid4()),
            "--env", "LW_MAX_EXPIRES_AT=" + expiry(seconds), "--mount", f"type=bind,src={test},dst=/opt/runtime-behavior.py,readonly", image)
    return name


def ready(name):
    for _ in range(200):
        result = subprocess.run(["docker", "exec", name, "python", "-c",
            "import socket; s=socket.socket(socket.AF_UNIX); s.connect('/run/labweaver/control.sock')"], capture_output=True)
        if result.returncode == 0:
            return
        time.sleep(.05)
    command("docker", "logs", name)
    raise RuntimeError("runtime socket did not become ready")


name = create(600)
try:
    ready(name)
    command("docker", "exec", name, "python", "/opt/runtime-behavior.py", "normal")
    command("docker", "restart", "--time", "0", name)
    ready(name)
    command("docker", "exec", name, "python", "/opt/runtime-behavior.py", "restart")
finally:
    command("docker", "logs", name)
    command("docker", "rm", "--force", name)
name = create(8)
try:
    ready(name)
    command("docker", "exec", name, "python", "/opt/runtime-behavior.py", "lifetime")
finally:
    command("docker", "logs", name)
    command("docker", "rm", "--force", name)
command(sys.executable, str(Path(__file__).with_name("run_grade_behavior.py")), image)
print("ALL local runtime behavior checks passed (Docker/runc, NOT gVisor or cluster acceptance)")
