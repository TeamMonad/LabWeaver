"""Trusted xv6 evaluator. Only lw-runtime's unprivileged child touches the submission."""
from pathlib import Path
import runpy


RUNNER = '/opt/xv6-lab/xv6-run'
BUILD = '/work/build'
CASES = ('smoke', 'filesystem')


def grade(execute, fixtures):
    # A failed toolchain, missing image inputs or runner failure is infrastructure,
    # not evidence for recording a zero. make exits 2 for a compilation error.
    compiled = execute([RUNNER, 'build', BUILD], 90)
    failure = None
    if compiled['state'] == 'timed_out':
        failure = 'compile_timeout'
    elif compiled['state'] != 'succeeded':
        if compiled.get('exitCode') != 2:
            raise RuntimeError('xv6 build runner unavailable')
        failure = 'compile_error'
    results = []
    earned = 0
    runtime_error = failure
    for name in CASES:
        if failure:
            results.append({'name': name, 'status': 'skipped', 'feedback': failure})
            continue
        commands = (fixtures / (name + '.in')).read_text()
        expected = (fixtures / (name + '.out')).read_text().rstrip('\n')
        status = execute([RUNNER, 'run', BUILD, commands], 25)
        feedback = None
        if status['state'] == 'timed_out' or status.get('exitCode') == 68:
            runtime_error = feedback = 'timed_out'
        elif status['state'] != 'succeeded':
            if status.get('exitCode') != 67 or not status['stderr']['text'].rstrip().endswith(
                    'run-xv6: xv6 did not produce a student result'):
                raise RuntimeError('xv6 emulator or test environment failed')
            feedback = 'No xv6-student output'
        elif status['stdout']['truncated'] or status['stdout']['text'].rstrip('\n') != expected:
            feedback = 'Output differs'
        if feedback is None:
            earned += 50
        results.append({'name': name, 'status': 'failed' if feedback else 'passed', 'feedback': feedback})
    verdict = ('runtime_error' if runtime_error else 'accepted' if earned == 100 else
               'partial' if earned else 'wrong_answer')
    return {'version': '1', 'verdict': verdict, 'score': {'earned': str(earned), 'max': '100'},
            'tests': results, 'artifacts': [], 'feedback': runtime_error or 'xv6 RISC-V / QEMU TCG'}


if __name__ == '__main__':
    reference = runpy.run_path('/opt/lw-grader.py')
    reference['write_result'](grade(reference['execute'], Path('/grader/private')))
