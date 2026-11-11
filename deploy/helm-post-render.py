#!/usr/bin/env -S python3 -I
"""Stamp only bootstrap ownership; Helm remains the sole owner of dependency specs."""
import sys
import yaml
# YAML 1.2 CRD enum '=' must remain a scalar, not PyYAML's unused value tag.
yaml.SafeLoader.add_constructor('tag:yaml.org,2002:value', yaml.SafeLoader.construct_scalar)

objects = list(yaml.safe_load_all(sys.stdin))
for obj in objects:
    if obj:
        metadata = obj.setdefault('metadata', {})
        metadata['annotations'] = metadata.get('annotations') or {}
        metadata['annotations']['labweaver.io/managed-by'] = 'v3-bootstrap'
yaml.safe_dump_all((obj for obj in objects if obj), sys.stdout, sort_keys=False)
