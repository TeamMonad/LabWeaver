#!/usr/bin/env python3
"""One migration Job, same canonical owner-separated apply for business and empty test template."""
import os
import subprocess
import urllib.parse

env = os.environ.copy()
subprocess.run(['/usr/local/bin/lw-migrate', 'apply'], env=env, check=True)
if env['LABWEAVER_STAGE'] in ('dev', 'test'):
    for key in list(env):
        if key == 'LABWEAVER_COORDINATOR_DATABASE_URL' or key.endswith('_MIGRATION_DATABASE_URL'):
            url = urllib.parse.urlsplit(env[key])
            env[key] = urllib.parse.urlunsplit(url._replace(path='/lw_test_template'))
    subprocess.run(['/usr/local/bin/lw-migrate', 'apply'], env=env, check=True)
