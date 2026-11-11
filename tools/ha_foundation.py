#!/usr/bin/env python3
"""Derive the three-host foundation from Bundle inventory; never maintain another values source."""
from __future__ import annotations

import copy
import json
import re
import sys
from urllib.parse import urlsplit


class HAError(ValueError):
    pass


def require(condition: bool, field: str) -> None:
    if not condition:
        raise HAError(f"LW_BUNDLE_HA_INVALID:platform_foundation_ha.{field}")




def https_endpoint(value: str, field: str):
    require(isinstance(value, str), field)
    try:
        endpoint = urlsplit(value)
        port = endpoint.port
    except ValueError as error:
        raise HAError(f"LW_BUNDLE_HA_INVALID:platform_foundation_ha.{field}") from error
    require(endpoint.scheme == "https" and bool(endpoint.hostname)
            and endpoint.username is None and endpoint.password is None
            and not endpoint.query and not endpoint.fragment
            and (port is None or port > 0), field)
    return endpoint


def validate_backup(config: dict, secret_name: str = "independent-backup-secrets") -> None:
    production = https_endpoint(config.get("productionObjectEndpoint", ""), "productionObjectEndpoint")
    backup = config.setdefault("backup", {})
    require(isinstance(backup, dict), "backup")
    allowed = {"endpoint", "destination", "failureDomain", "credentialsSecret", "caSecret", "archiveTimeoutSeconds", "baseBackupSchedule", "retentionDays", "userDataSchedule", "userDataRetentionDays"}
    require(not set(backup) - allowed, "backup")
    for field in ("credentialsSecret", "caSecret"):
        require(backup.get(field) == secret_name, f"backup.{field}")
    endpoint = https_endpoint(backup.get("endpoint", ""), "backup.endpoint")
    require(endpoint.hostname != production.hostname, "backup.endpoint")
    require(isinstance(backup.get("failureDomain"), str) and bool(backup["failureDomain"]) and backup["failureDomain"] != config["failureDomain"], "backup.failureDomain")
    require(isinstance(backup.get("destination"), str) and bool(re.fullmatch(r"s3://[a-z0-9][a-z0-9.-]+/[A-Za-z0-9_./-]*", backup["destination"])), "backup.destination")
    backup.setdefault("archiveTimeoutSeconds", 300)
    require(type(backup["archiveTimeoutSeconds"]) is int and 1 <= backup["archiveTimeoutSeconds"] <= 300, "backup.archiveTimeoutSeconds")
    # Six-field CNPG cron; daily schedules cannot silently exceed the RPO.
    for field, default in (("baseBackupSchedule", "0 0 2 * * *"), ("userDataSchedule", "0 0 3 * * *")):
        backup.setdefault(field, default)
        require(isinstance(backup[field], str) and bool(re.fullmatch(r"[0-5]?\d [0-5]?\d (?:[01]?\d|2[0-3]) \* \* \*", backup[field])), f"backup.{field}")
    for field in ("retentionDays", "userDataRetentionDays"):
        backup.setdefault(field, 30)
        require(type(backup[field]) is int and backup[field] >= 7, f"backup.{field}")


def validate_identity(raw: dict) -> dict:
    try:
        require(isinstance(raw, dict), "profile")
        config = copy.deepcopy(raw)
        require(set(config) <= {"failureDomain", "productionObjectEndpoint", "backup"}, "profile")
        require(isinstance(config.get("failureDomain"), str) and bool(config["failureDomain"]), "failureDomain")
        validate_backup(config, "identity-backup-secrets")
        require(not {"userDataSchedule", "userDataRetentionDays"} & set(raw.get("backup", {})), "backup")
        config["backup"].pop("userDataSchedule")
        config["backup"].pop("userDataRetentionDays")
        return config
    except HAError as error:
        raise HAError(str(error).replace("platform_foundation_ha.", "identity_foundation_ha.")) from error




def main() -> int:
    try:
        value = json.load(sys.stdin)
        require(sys.argv[1:] == ["identity"], "command")
        print(json.dumps(validate_identity(value)))
    except (HAError, KeyError, TypeError, ValueError) as error:
        print(str(error) if isinstance(error, HAError) else "LW_BUNDLE_HA_RENDER_INVALID", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
