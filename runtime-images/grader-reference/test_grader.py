"""Exercise the real compiler, program limits and scoring with fixed test sources.

The production entrypoint runs exclusively through the native UID1000 runtime.
These local tests never accept paths or programs from the caller.
"""
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import unittest

import grader


class ReferenceGraderTest(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.work = Path(root.name)

    def execute(self, argv, timeout):
        with subprocess.Popen(argv, cwd=self.work, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                              text=True, start_new_session=True) as proc:
            try:
                stdout, _ = proc.communicate(timeout=timeout)
                state = 'succeeded' if proc.returncode == 0 else 'failed'
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGKILL)
                stdout, _ = proc.communicate()
                state = 'timed_out'
        return {'state': state, 'stdout': {'text': stdout, 'truncated': False}}

    def grade(self, code, source='main.c', tests=None):
        (self.work / source).write_text(code)
        return grader.grade(source, tests or grader.cases(source), self.execute)

    def test_cpp_addition(self):
        result = self.grade('#include <iostream>\nint main(){int a,b;std::cin>>a>>b;std::cout<<a+b;}', 'main.cpp')
        self.assertEqual(result['verdict'], 'accepted')
        self.assertEqual(result['score']['earned'], result['score']['max'])

    def test_c_weighted_cases_and_input_not_shell_source(self):
        tests = [{'name': 'one', 'stdin': '$(touch injected)', 'expectedStdout': '$(touch injected)', 'weight': '2.25'},
                 {'name': 'two', 'stdin': 'x', 'expectedStdout': 'y', 'weight': '7.75'}]
        result = self.grade('#include <stdio.h>\nint main(){int c;while((c=getchar())!=EOF)putchar(c);}', tests=tests)
        self.assertEqual(result['verdict'], 'partial')
        self.assertEqual(result['score'], {'earned': '2.25', 'max': '10.00'})
        self.assertFalse((self.work / 'injected').exists())

    def test_wrong_output_and_forged_workspace_result(self):
        (self.work / 'cases.json').write_text('{"tests":[]}')
        result = self.grade('#include <stdio.h>\nint main(){FILE*f=fopen("result.json","w");fputs("{\\"verdict\\":\\"accepted\\"}",f);fclose(f);puts("wrong");}')
        self.assertEqual(result['verdict'], 'wrong_answer')
        self.assertEqual(result['score']['earned'], '0')

    def test_compile_timeout_and_memory_failure_are_not_accepted(self):
        for source, expected in [('not a C program', 'compile_error'),
                                 ('int main(){for(;;){}}', 'timed_out'),
                                 ('#include <stdlib.h>\nint main(){return malloc(512UL<<20)?0:1;}', 'failed')]:
            with self.subTest(expected=expected):
                result = self.grade(source)
                self.assertEqual(result['verdict'], 'runtime_error')
                self.assertEqual(result['feedback'], expected)
                self.assertEqual(result['score']['earned'], '0')


if __name__ == '__main__':
    unittest.main()
