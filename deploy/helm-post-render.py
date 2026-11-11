#!/usr/bin/env python3
"""Stamp only bootstrap ownership; Helm remains the sole owner of dependency specs."""
import sys
import yaml

objects = list(yaml.safe_load_all(sys.stdin))
for obj in objects:
    if obj:
        obj.setdefault('metadata', {}).setdefault('annotations', {})['labweaver.io/managed-by'] = 'v3-bootstrap'
yaml.safe_dump_all((obj for obj in objects if obj), sys.stdout, sort_keys=False)
