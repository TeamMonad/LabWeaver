#!/usr/bin/env python3
"""Materialize only canonical migration inputs, not Kubernetes projection internals."""
import json
import os
from pathlib import Path
import shutil
import sys

os.umask(0o077)
source, destination, manifest = map(Path, sys.argv[1:])
for name in json.loads(manifest.read_text()):
    relative = Path(name)
    if relative.is_absolute() or '..' in relative.parts:
        raise ValueError('migration input path must be relative to its canonical root')
    target = destination / relative
    target.parent.mkdir(parents=True, exist_ok=True)
    with (source / relative).open('rb') as input_file, target.open('xb') as output_file:
        shutil.copyfileobj(input_file, output_file)
