#!/usr/bin/env python3
"""Run in an isolated test Agent against PID1, real native pi and Toolbox. No model call."""
import json
import os
from pathlib import Path
import select
import shlex
import subprocess
import time
import uuid

from behavior import RUNTIME, request, wire


def identifier():
    return str(uuid.uuid4())


def eventually(predicate, detail):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(.05)
    raise AssertionError(detail)


def rejected(status, op, **fields):
    response, _ = wire(dict(op=op, **fields))
    assert not response["ok"] and response["error"]["status"] == status, op


def stop(session):
    request("piStop", sessionId=session, deliveryId=identifier())
    eventually(lambda: request("piStatus", sessionId=session)["status"] == "stopped",
               "native pi did not actually stop")


def attach(terminal):
    argv = [RUNTIME, "terminal-attach", terminal["sessionId"]]
    assert terminal["terminalId"] == terminal["sessionId"] and terminal["attachArgv"] == argv
    with subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as client:
        try:
            deadline = time.monotonic() + 12
            screen = bytearray()
            while time.monotonic() < deadline:
                if select.select([client.stdout], [], [], .25)[0]:
                    chunk = os.read(client.stdout.fileno(), 16384)
                    assert chunk, "tmux client lost the native session"
                    screen.extend(chunk)
                    if b"qengine" in screen or b"qwen4-35b-a3b" in screen:
                        break
            else:
                raise AssertionError("native pi TUI never appeared on the PTY")
            client.stdin.write(b"\x02d")  # tmux detach, not terminate
            client.stdin.flush()
            client.wait(timeout=5)
        finally:
            if client.poll() is None:
                client.kill()
    assert request("piStatus", sessionId=terminal["sessionId"])["status"] == "running"


def main():
    pid1 = dict(line.split(":", 1) for line in Path("/proc/1/status").read_text().splitlines())
    assert all(int(pid1[k], 16) == 0xe1 for k in ("CapEff", "CapPrm"))
    assert int(pid1["NoNewPrivs"]) == 1
    assert not Path("/var/run/secrets/kubernetes.io/serviceaccount/token").exists()
    session, writer, other = identifier(), identifier(), identifier()
    rejected(403, "terminalOpen", terminalId=identifier())
    rejected(403, "start", executionId=identifier(), shell="id")
    start = dict(sessionId=session, mode="rpc", resume=False, deliveryId=identifier())
    created = request("piStart", **start)
    assert created["status"] == "running" and created["terminalId"] is None
    assert request("piStart", **start) == created
    rejected(409, "piStop", sessionId=session, deliveryId=start["deliveryId"])
    request("piWriterAcquire", sessionId=session, writerId=writer, deliveryId=identifier())
    rejected(409, "piWriterAcquire", sessionId=session, writerId=other)
    offset = 0
    records = []

    def rpc(kind, **values):
        nonlocal offset
        key = identifier() + "\u2028single-record\u2029"
        delivery = dict(sessionId=session, writerId=writer, deliveryId=identifier(),
                        record=dict(type=kind, id=key, **values))
        accepted = request("piInput", **delivery)
        assert request("piInput", **delivery) == accepted
        rejected(409, "piInput", **dict(delivery, record={"type": "get_messages"}))

        def answer():
            nonlocal offset
            page = request("piOutput", sessionId=session, after=offset, limit=100)
            for entry in page["records"]:
                assert entry["offset"] == offset
                offset = entry["nextOffset"]
                records.append(entry["record"])
            assert page["nextOffset"] == offset
            return next((r for r in records if r.get("id") == key and r["type"] == "response"), None)

        response = eventually(answer, f"native pi did not answer {kind}")
        assert response["success"], kind
        assert sum(r.get("id") == key and r["type"] == "response" for r in records) == 1
        return response["data"]

    state = rpc("get_state")
    assert state["model"]["provider"] == "qengine" and state["model"]["id"] == "qwen4-35b-a3b"
    assert Path(state["sessionFile"]).parent == Path("/var/lib/labweaver/pi-sessions") / session
    # Exercise the actual native tool process; report only a detached PID, never environment values.
    probe = """
import os, subprocess
from pathlib import Path
assert os.getuid() == os.getgid() == 1000
fields = dict(line.split(':', 1) for line in Path('/proc/self/status').read_text().splitlines())
assert all(int(fields[k], 16) == 0 for k in ('CapInh','CapPrm','CapEff','CapAmb'))
assert int(fields['NoNewPrivs']) == 1
assert not Path('/var/run/secrets/kubernetes.io/serviceaccount/token').exists()
assert not any(name.lower().endswith('_proxy') or name.startswith('KUBERNETES_') for name in os.environ)
assert 'LABWEAVER_MODEL_API_KEY' not in os.environ
assert not Path('/workspace/untrusted-extension-loaded').exists()
assert Path.cwd() == Path('/var/lib/labweaver')
assert Path(os.environ['PI_CODING_AGENT_DIR']) == Path('/var/lib/labweaver/pi-config')
for name in ('settings.json','models.json'):
    info = (Path(os.environ['PI_CODING_AGENT_DIR']) / name).stat()
    assert info.st_uid == 1000 and info.st_mode & 0o777 == 0o600
print(subprocess.Popen(['sleep','120'], start_new_session=True, stdin=subprocess.DEVNULL,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).pid)
"""
    observed = rpc("bash", command="python3 -c " + shlex.quote(probe))
    assert observed["exitCode"] == 0, "UID/capability, mount or environment isolation failed"
    detached = Path("/proc") / str(int(observed["output"].strip()))
    assert detached.exists(), "detached test process not found"
    request("piWriterRenew", sessionId=session, writerId=writer)
    request("piWriterRelease", sessionId=session, writerId=writer, deliveryId=identifier())
    request("piWriterAcquire", sessionId=session, writerId=other)
    rejected(409, "piInput", sessionId=session, writerId=writer, deliveryId=identifier(), record={"type": "get_state"})
    rejected(400, "piOutput", sessionId=session, after=1, limit=1)
    terminal = request("piStart", sessionId=identifier(), mode="interactive", resume=False)
    attach(terminal)
    stop(session)
    assert not detached.exists(), "pi stop left a detached tool alive"
    assert request("piStop", sessionId=session)["status"] == "stopped"
    attach(terminal)
    stop(terminal["sessionId"])
    for private, target in ((f"/var/lib/lw-runtime/pi/{session}", "stdout.jsonl"),
                            ("/var/lib/labweaver/pi-config", "settings.json")):
        link = Path("/workspace") / identifier()
        # Agent root lacks DAC_OVERRIDE: write the shared symlink as its real owner.
        subprocess.run(["ln", "-s", private, link], user=1000, group=1000, check=True)
        try:
            rejected(400, "fileRead", path=f"{link.name}/{target}", view="text")
        finally:
            subprocess.run(["unlink", link], user=1000, group=1000, check=True)
    rejected(409, "piStart", sessionId=session, mode="interactive", resume=True)
    resumed = request("piStart", sessionId=session, mode="rpc", resume=True)
    assert resumed["incarnation"] != created["incarnation"] and resumed["nextOffset"] == offset
    request("piWriterAcquire", sessionId=session, writerId=writer)
    rpc("get_state")
    stop(session)
    assert not any(record.get("type") == "extension_error" for record in records)
    print("PASS native pi RPC, qengine defaults, UID1000 isolation, writer/replay, LF offsets, tmux reattach, detached cleanup and resume")


if __name__ == "__main__":
    main()
