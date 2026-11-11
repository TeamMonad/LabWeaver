# Protected reference grader

Build from the repository root:

```sh
docker build -f runtime-images/grader-reference/Dockerfile -t labweaver-grader-reference:e1 .
```

The image pins Rust/Python by digest and Debian packages by snapshot. It contains `lw-runtime grade -- python3 /opt/lw-grader.py`. Runtime remains PID1, launches the trusted root grader, and exposes its existing root0600 control socket. Student subprocesses run only through runtime start as UID/GID1000 with empty capabilities. Hidden rubric `/grader/private/cases.json` and `/grader/results` are root0700. When the grader exits, runtime TERM/KILLs and reaps every remaining descendant before returning the grader status; process group/session escape does not avoid cleanup.

The bundled arithmetic rubric is a real example: submit `solution.py` that sums its two numeric argv values. Two deterministic comparisons carry 50 Credits-independent score points each. For another rubric, mount a trusted JSON `tests` array at `/grader/private/cases.json` with unique `name`, nonnegative decimal-string `weight`, `argv`, `expectedStdout`, optional timeoutSeconds. Expected answers are not mounted in /workspace. The grader emits the fixed result v1 JSON, not a platform/LLM-created score. `LW_GRADER_RESULT_PATH` (relative, default `result.json`) chooses the protected result location. Malformed rubrics or failed result writes exit nonzero; they do not generate a zero grade.

Resource's evaluation Task compiler must provide frozen submission files in `/workspace`, immutable hidden materials in the grader-only mount, runtime generation/lifetime environment, cap-drop=ALL plus SETUID/SETGID/KILL/CHOWN, no-new-privileges, and a result uploader sidecar with an attempt-only upload capability. No platform, course, S3 permanent or client credential may be in the student container. Result upload completion must precede Job Complete. An absent result after exit0 is a protocol/infrastructure failure, never an implicit zero score.

`python3 runtime-images/sandbox-runtime/tests/run_grade_behavior.py labweaver-grader-reference:e1` covers grader exit0/exit7, a TERM-ignoring student that outlives the grader, and student denial when reading hidden files/writing results. The normal runtime Docker suite invokes the same cases. These tests use Docker/runc and do not claim gVisor/cluster acceptance.

Sidecar synchronization: after cleanup/reaping, runtime atomically writes and fsyncs `/grader/results/.lw-grader-complete.json` with `{version:"1",exitCode,completedAt}` before exiting. The uploader waits for this marker, publishes the configured result only when exitCode is zero, and terminates promptly without a numeric grade when it is nonzero. A missing marker remains an infrastructure/lifecycle failure. The result volume is never a student workspace mount.
