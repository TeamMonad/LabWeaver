#!/usr/bin/env python3
"""Behavior assertions executed INSIDE the workload image (toolbox mounted), against PID1."""
import base64
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import pwd
import subprocess
import sys
import time
import uuid

TERMINAL = {"succeeded", "failed", "cancelled", "timed_out", "interrupted"}
TRACKED = {}
RUNTIME = "/opt/labweaver/bin/lw-runtime"
SECRET_SHA256 = hashlib.sha256(b"s3cr3t-behavior-value").hexdigest()


def process_identity(pid):
    try:
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
        return int(fields[1]), int(fields[19])
    except (FileNotFoundError, ProcessLookupError):
        return None


def observe_tree(identifier, supervisor):
    processes = {}
    for entry in Path("/proc").iterdir():
        if entry.name.isdigit():
            identity = process_identity(int(entry.name))
            if identity is not None:
                processes[int(entry.name)] = identity
    parents = [supervisor]
    observed = TRACKED.setdefault(identifier, {})
    while parents:
        parent = parents.pop()
        for pid, (ppid, ticks) in processes.items():
            if ppid == parent:
                observed[pid] = ticks
                parents.append(pid)


def wire(body, payload=b""):
    process = subprocess.run([RUNTIME, "request"], input=json.dumps(body).encode() + b"\n" + payload,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=40)
    assert process.returncode == 0, process.stderr
    first, _, raw = process.stdout.partition(b"\n")
    assert first, process.stderr
    return json.loads(first), raw


def request(op, **kwargs):
    response, raw = wire({"op": op, **kwargs})
    assert response["ok"], response
    assert not raw, raw[:100]
    return response["result"]


def start(shell=None, argv=None, timeout=120, identifier=None):
    body = {"op": "start", "executionId": identifier or str(uuid.uuid4()), "timeoutSeconds": timeout}
    body["argv" if argv is not None else "shell"] = argv if argv is not None else shell
    result, _ = wire(body)
    assert result["ok"], result
    return body["executionId"], body


def status(identifier):
    result = request("status", executionId=identifier)
    if result["state"] == "running" and result["supervisor"]:
        observe_tree(identifier, result["supervisor"]["pid"])
    return result


def wait(identifier, desired=None):
    deadline = time.monotonic() + 25
    while time.monotonic() < deadline:
        result = status(identifier)
        if result["state"] in TERMINAL:
            assert desired is None or result["state"] == desired, result
            return result
        time.sleep(.04)
    raise AssertionError(f"execution did not finish: {status(identifier)}")


def running(identifier):
    for _ in range(200):
        result = status(identifier)
        if result["state"] == "running":
            return
        assert result["state"] == "queued", result
        time.sleep(.025)
    raise AssertionError("never started")


def gone(identifier):
    observed = TRACKED.pop(identifier, {})
    assert observed, f"no independently observed process tree for {identifier}"
    for pid, ticks in observed.items():
        current = process_identity(pid)
        assert current is None or current[1] != ticks, (identifier, pid, ticks, current)


def child_identity(expect_nnp):
    probe = ("import hashlib,os,pwd; u=pwd.getpwuid(1000); s=open('/proc/self/status').read();"
             "assert os.getuid()==1000 and os.getgid()==u.pw_gid and os.getgroups()==[u.pw_gid], os.getgroups();"
             "assert 'CapEff:\\t0000000000000000' in s;"
             f"assert 'NoNewPrivs:\\t{1 if expect_nnp else 0}' in s, s;"
             "e=os.environ; assert e['HOME']==u.pw_dir and e['USER']==u.pw_name and e['LOGNAME']==u.pw_name, dict(e);"
             "assert e['PATH'].startswith('/opt/venv/bin:') and e['PATH'].endswith(':/opt/labweaver/bin'), e['PATH'];"
             "assert e['LANG']=='C.UTF-8' and e['SHELL']=='/bin/bash' and e['A']=='1';"
             f"assert hashlib.sha256(e['TOKEN'].encode()).hexdigest()=='{SECRET_SHA256}';"
             "assert not any(k.startswith('LW_') for k in e) and 'DOCKER_HOST' not in e;"
             "print('identity-ok', u.pw_name)")
    identifier, _ = start(argv=["python", "-c", probe])
    assert "identity-ok" in wait(identifier, "succeeded")["stdout"]["text"]


def normal():
    # This is the production entrypoint, not a test daemon or alternate backend.
    assert Path("/proc/1/cmdline").read_bytes().startswith(RUNTIME.encode() + b"\x00serve")
    root_status = Path("/proc/1/status").read_text()
    assert "CapEff:\t00000000000000e1" in root_status, root_status
    assert (Path("/var/lib/lw-runtime").stat().st_mode & 0o777) == 0o700
    assert (Path("/run/labweaver/control.sock").stat().st_mode & 0o777) == 0o600
    child_identity(expect_nnp=True)
    home = Path(pwd.getpwuid(1000).pw_dir)
    assert (home.stat().st_mode & 0o777) == 0o700 and home.stat().st_uid == 1000
    assert not Path("/etc/sudoers.d/labweaver").exists()
    identifier, _ = start("sudo -n true")
    assert wait(identifier)["exitCode"] != 0
    identifier, _ = start(argv=["bash", "-c", "printf %s \"$A\""])
    assert wait(identifier, "succeeded")["stdout"]["text"] == "1"
    print("PASS production PID1, UID1000 image account/primary group, env.json, PATH rule, no_new_privs and sudo denied", flush=True)

    identifier, body = start(argv=["/bin/bash", "-c", "printf out; printf err >&2; exit 0"])
    result = wait(identifier, "succeeded")
    assert result["exitCode"] == 0 and result["stdout"]["text"] == "out" and result["stderr"]["text"] == "err", result
    assert request("cancel", executionId=identifier)["state"] == "succeeded"
    replay, _ = wire(body)
    assert replay["result"]["startedAt"] == result["startedAt"]
    body["argv"] = ["true"]
    conflict, _ = wire(body)
    assert not conflict["ok"] and conflict["error"]["status"] == 409
    identifier, _ = start(argv=["/bin/bash", "-c", "exit 7"])
    assert wait(identifier, "failed")["exitCode"] == 7
    print("PASS exit0/exit7, stdout/stderr separation, immutable cancel and ID replay/conflict", flush=True)

    identifier, _ = start("sleep 30", timeout=1)
    wait(identifier, "timed_out"); gone(identifier)
    identifier, _ = start("trap '' TERM; while :; do printf x; sleep .1; done", timeout=1)
    began = time.monotonic()
    wait(identifier, "timed_out"); gone(identifier)
    assert time.monotonic() - began >= 4.5
    print("PASS timeout, TERM-ignore/KILL grace and confirmed process-tree exit", flush=True)

    cases = {
        "pipeline": "(while :; do printf x; sleep .1; done) | (cat | cat)",
        "early_leader": "(trap '' TERM; while :; do echo x >> /workspace/early-writes; sleep .1; done) & exit 0",
        "escaped_session": "python -c 'import os,time; p=os.fork(); os._exit(0) if p else None; os.setsid(); time.sleep(30)'",
    }
    for label, shell in cases.items():
        identifier, _ = start(shell)
        running(identifier); time.sleep(.2)
        result = request("cancel", executionId=identifier, cancelReason="session_deleted")
        assert result["cancelRequested"]
        result = wait(identifier, "cancelled"); gone(identifier)
        assert result["cancelReason"] == "session_deleted", result
        if label == "early_leader":
            old = Path("/workspace/early-writes").read_bytes(); time.sleep(.2)
            assert old == Path("/workspace/early-writes").read_bytes()
        print(f"PASS {label} cancellation including descendants", flush=True)

    blocker, _ = start("sleep 30"); running(blocker)
    queued, _ = start("echo forbidden > /workspace/queued-ran")
    assert status(queued)["state"] == "queued"
    request("cancel", executionId=queued)
    wait(queued, "cancelled")
    request("cancel", executionId=blocker); wait(blocker, "cancelled")
    assert not Path("/workspace/queued-ran").exists()
    print("PASS FIFO queued cancellation never starts", flush=True)

    identifier, _ = start(argv=["python", "-c", "import os; os.write(1,b'\\xff\\x00'+b'0123456789'*10000); os.write(2,b'err\\xfe')"])
    wait(identifier, "succeeded")
    chunks = {"stdout": bytearray(), "stderr": bytearray()}
    after = "0"; ids = []
    while True:
        result = request("output", executionId=identifier, after=after, limit=2)
        events = result["events"]
        if not events:
            break
        for event in events:
            ids.append(int(event["id"]))
            if event["type"] in chunks:
                target = chunks[event["type"]]
                assert event["offset"] == len(target)
                target.extend(base64.b64decode(event["data"]))
        after = result["nextEventId"]
    assert ids == sorted(set(ids))
    assert bytes(chunks["stdout"]) == b"\xff\x00" + b"0123456789" * 10000
    assert bytes(chunks["stderr"]) == b"err\xfe"
    assert status(identifier)["stdout"]["truncated"]
    print("PASS monotonic event-id/byte-offset resume and 64KiB preview truncation", flush=True)

    blob = bytes(range(256)) * 1000
    response, _ = wire({"op": "fileWrite", "path": "nested/binary", "contentLength": len(blob)}, blob)
    assert response["ok"], response
    digest = hashlib.sha256(blob).hexdigest()
    assert response["result"]["sha256"] == digest
    response, raw = wire({"op": "fileRead", "path": "nested/binary"})
    assert response["ok"] and raw == blob and response["result"]["contentLength"] == len(blob)
    response, _ = wire({"op": "fileWrite", "path": "nested/binary", "contentLength": 1, "ifMatch": "0" * 64}, b"x")
    assert not response["ok"] and response["error"]["status"] == 409
    response, _ = wire({"op": "fileWrite", "path": "nested/binary", "contentLength": 20}, b"short")
    assert not response["ok"]
    response, raw = wire({"op": "fileRead", "path": "nested/binary"})
    assert raw == blob
    response, _ = wire({"op": "fileWrite", "path": "text", "contentLength": 3}, b"old")
    response, _ = wire({"op": "fileWrite", "path": "text", "contentLength": 3, "ifMatch": hashlib.sha256(b"old").hexdigest()}, b"new")
    assert response["ok"], response
    assert request("fileRead", path="text", view="text")["text"] == "new"
    with ThreadPoolExecutor(max_workers=2) as pool:
        futures = [pool.submit(wire, {"op": "fileWrite", "path": "text", "contentLength": 3,
                    "ifMatch": hashlib.sha256(b"new").hexdigest()}, value) for value in (b"one", b"two")]
        responses = [future.result()[0] for future in futures]
    assert sum(response["ok"] for response in responses) == 1, responses
    assert all(response["ok"] or response["error"]["status"] == 409 for response in responses), responses
    request("fileWrite", path="empty/file", contentLength=0)
    identifier, _ = start(argv=["python", "-c", "import os; os.unlink('/workspace/empty/file')"])
    wait(identifier, "succeeded")
    assert request("fileList", path="empty")["entries"] == []
    response, _ = wire({"op": "fileRead", "path": "missing"})
    assert response["error"]["status"] == 404
    first = request("fileList", path="", limit=1)
    assert first["nextCursor"]
    second = request("fileList", path="", limit=1, cursor=first["nextCursor"])
    assert first["entries"][0]["name"] < second["entries"][0]["name"]
    print("PASS binary roundtrip, atomic failed upload, If-Match CAS, text/hash, empty/paged list, missing404", flush=True)

    Path("/tmp/outside-runtime-test").write_bytes(b"protected")
    os.chown("/tmp/outside-runtime-test", 1000, 1000)
    identifier, _ = start(argv=["python", "-c", "import os; os.symlink('/tmp/outside-runtime-test','/workspace/escape'); os.symlink('/tmp','/workspace/escape-dir')"])
    wait(identifier, "succeeded")
    for path in ("../tmp/outside-runtime-test", "/tmp/outside-runtime-test", "escape"):
        for op in ("fileRead", "fileWrite"):
            body = {"op": op, "path": path}
            if op == "fileWrite":
                body["contentLength"] = 1
            response, _ = wire(body, b"x" if op == "fileWrite" else b"")
            assert not response["ok"], (body, response)
    response, _ = wire({"op": "fileWrite", "path": "escape-dir/outside-runtime-test", "contentLength": 1}, b"x")
    assert not response["ok"]
    assert Path("/tmp/outside-runtime-test").read_bytes() == b"protected"
    print("PASS parent traversal/absolute/outward-leaf-and-directory symlink confinement, target unchanged", flush=True)

    identifier, _ = start(argv=["python", "-c", "import os; b=b'x'*65536; [os.write(1,b) for _ in range(1100)]"], timeout=30)
    result = wait(identifier, "failed")
    assert result["diagnosticCode"] == "output_limit_exceeded", result
    directory = Path("/var/lib/lw-runtime") / identifier
    total = sum((directory / stream).stat().st_size for stream in ("stdout", "stderr"))
    assert total == 64 * 1024 * 1024, total
    print("PASS persisted 64MiB cap, explicit output_limit_exceeded, partial output retained", flush=True)

    terminal_id = str(uuid.uuid4())
    terminal = request("terminalOpen", terminalId=terminal_id)
    assert terminal["attachArgv"][0] == RUNTIME
    assert request("terminalOpen", terminalId=terminal_id)["session"] == terminal["session"]
    marker = Path(terminal["activityPath"])
    assert not marker.exists()
    process = subprocess.Popen(terminal["attachArgv"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    process.stdin.write(b'printf "%s|%s|%s" "$TERM" "$TERMINFO_DIRS" "$A" > /workspace/terminal-proof\n'); process.stdin.flush()
    deadline = time.monotonic() + 5
    while not Path("/workspace/terminal-proof").exists() and time.monotonic() < deadline:
        time.sleep(.04)
    time.sleep(.2)
    term, terminfo, value = Path("/workspace/terminal-proof").read_text().split("|")
    assert terminfo == "/opt/labweaver/share/terminfo" and value == "1" and term, (term, terminfo, value)
    assert marker.exists()
    process.stdin.close(); process.wait(timeout=5)
    assert request("terminalOpen", terminalId=terminal_id)["session"] == terminal["session"]
    for record in Path("/var/lib/lw-runtime").rglob("*"):
        if record.is_file():
            assert b"s3cr3t-behavior-value" not in record.read_bytes(), record
    print("PASS persistent toolbox tmux, terminal env, actual-input activity, detached reuse, no secret in runtime state", flush=True)

    identifier, body = start("echo once >> /workspace/restart-proof; sleep 120")
    running(identifier)
    Path("/var/lib/lw-runtime/restart-test.json").write_text(json.dumps({"id": identifier, "body": body}))
    print(f"PASS restart preparation executionId={identifier}", flush=True)


def restart():
    original = json.loads(Path("/var/lib/lw-runtime/restart-test.json").read_text())
    identifier = original["id"]
    result = wait(identifier, "interrupted")
    response, _ = wire(original["body"])
    assert response["ok"] and response["result"]["state"] == "interrupted"
    assert response["result"]["startedAt"] == result["startedAt"]
    assert Path("/workspace/restart-proof").read_text() == "once\n"
    print("PASS runtime/container restart -> interrupted; replay never reruns and workspace retained", flush=True)


def lifetime():
    identifier, _ = start("while :; do echo x; sleep .1; done")
    running(identifier)
    result = wait(identifier, "cancelled")
    assert result["cancelReason"] == "max_lifetime", result
    gone(identifier)
    response, _ = wire({"op": "start", "executionId": str(uuid.uuid4()), "shell": "true"})
    assert not response["ok"] and response["error"]["status"] == 409
    print("PASS absolute maxExpiresAt without API connection, max_lifetime reason and new-start rejection", flush=True)


def sudo():
    child_identity(expect_nnp=False)
    sudoers = Path("/etc/sudoers.d/labweaver")
    assert (sudoers.stat().st_mode & 0o777) == 0o440 and sudoers.stat().st_uid == 0
    identifier, _ = start("sudo -n id -u")
    result = wait(identifier, "succeeded")
    assert result["stdout"]["text"].strip() == "0", result
    print("PASS LW_SUDO=true: no_new_privs off, sudoers 0440, sudo -n id -u -> 0", flush=True)


if __name__ == "__main__":
    {"normal": normal, "restart": restart, "lifetime": lifetime, "sudo": sudo}[sys.argv[1]]()
