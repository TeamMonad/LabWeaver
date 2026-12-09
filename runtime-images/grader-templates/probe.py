#!/usr/bin/env python3
"""Trusted vm_probe rubric (M11).

The probe Task runs in the student project's namespace with egress disabled. Its
per-run NetworkPolicy only permits TCP 22 to the VM named in the task payload, so
this script can reach exactly one host: the input evidence identifies the same
resource id and generation. A missing key or user makes the connection fail; the
result then says `invalidEvidence` and the teacher must review it manually instead
of recording a zero.
"""
import json
import os
import subprocess
import time
from pathlib import Path

RESULT_PATH = Path("/grader/results") / os.environ.get("LW_PROBE_RESULT", "result.json")
INPUT_PATH = Path("/grader/private/probe.json")


def fail(feedback):
    return {
        "version": "1",
        "verdict": "partial",
        "score": {"earned": "0", "max": "0"},
        "tests": [],
        "artifacts": [],
        "feedback": feedback,
    }


def main():
    evidence = json.loads(INPUT_PATH.read_text())
    host = evidence.get("host")
    user = evidence.get("user", "lw-probe")
    key = evidence.get("keyPath", "/grader/private/id_ed25519")
    tests = evidence.get("tests") or []
    observed_at = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    evidence_text = (
        f"resourceId={evidence.get('resourceId', '')};"
        f"generation={evidence.get('generation', '')};observedAt={observed_at}"
    )
    if not host or not tests or len(tests) > 100:
        result = fail(f"invalidEvidence: probe input is incomplete ({evidence_text})")
        RESULT_PATH.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        RESULT_PATH.write_text(json.dumps(result, allow_nan=False))
        return
    base = [
        "ssh",
        "-i",
        key,
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=no",
        "-o",
        "UserKnownHostsFile=/dev/null",
        "-o",
        "ConnectTimeout=10",
    ]
    results = []
    passed = 0
    evidence_invalid = False
    for case in tests:
        argv = " ".join(case.get("argv") or [])
        command = base + [f"{user}@{host}", argv]
        try:
            completed = subprocess.run(
                command,
                capture_output=True,
                text=True,
                timeout=case.get("timeoutSeconds", 30),
                check=False,
            )
        except subprocess.TimeoutExpired:
            results.append({"name": case["name"], "status": "failed", "feedback": "timeout"})
            continue
        if completed.returncode == 255:
            # ssh itself failed: the VM, key or probe user is missing. Never score 0.
            evidence_invalid = True
            results.append(
                {
                    "name": case["name"],
                    "status": "skipped",
                    "feedback": "invalidEvidence: SSH evidence unavailable",
                }
            )
            continue
        ok = completed.returncode == 0 and completed.stdout.strip() == str(
            case.get("expectedStdout", "")
        ).strip()
        if ok:
            passed += 1
        results.append(
            {
                "name": case["name"],
                "status": "passed" if ok else "failed",
                "feedback": (completed.stderr or "").strip()[:512] or None,
            }
        )
    total = len(tests)
    result = {
        "version": "1",
        "verdict": "accepted" if passed == total else "wrong_answer",
        "score": {"earned": str(passed), "max": str(total)},
        "tests": results,
        "artifacts": [],
        "feedback": evidence_text,
    }
    if evidence_invalid:
        result["verdict"] = "partial"
        result["feedback"] = f"invalidEvidence: {evidence_text}"
    RESULT_PATH.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    RESULT_PATH.write_text(json.dumps(result, allow_nan=False))


if __name__ == "__main__":
    main()
