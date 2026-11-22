"""Pure M8 identity inputs: SMTP resolution, campus IdP inputs, realm policy, identity drift."""

import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "deploy"))
import cluster_identity as identity  # noqa: E402


class FakeSite:
    def portal(self, stage):
        return stage + ".labweaver.example.edu"


def protected(directory, name, text):
    path = Path(directory) / name
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as stream:
        stream.write(text)
    return path


class SmtpTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.private = Path(self.directory.name)
        self.private.chmod(0o700)

    def tearDown(self):
        self.directory.cleanup()

    def test_dev_and_test_always_use_the_stage_mailpit(self):
        protected(self.private, "mailpit-dev.json", json.dumps(identity.mailpit_credentials()))
        config = {"smtp_host": "smtp.school.example", "smtp_port": 587, "smtp_from": "a@school.example", "smtp_username": "u", "smtp_password_file": "/nonexistent"}
        settings = identity.smtp_settings(config, FakeSite(), "dev", self.private)
        self.assertEqual(settings["host"], "mailpit.lw-dev.svc")
        self.assertEqual(settings["port"], identity.MAILPIT_SMTP_PORT)
        self.assertEqual(settings["from"], "noreply@dev.labweaver.example.edu")
        self.assertEqual(settings["tls"], "starttls")
        realm = identity.realm_smtp_server(settings, "dev")
        self.assertEqual((realm["starttls"], realm["ssl"], realm["auth"]), ("false", "false", "true"))
        supervisor = identity.supervisor_smtp(settings, "/etc/labweaver/smtp-password")
        self.assertNotIn("password", supervisor)
        self.assertEqual(supervisor["passwordSecretRef"], "/etc/labweaver/smtp-password")

    def test_prod_without_inputs_has_no_smtp(self):
        self.assertIsNone(identity.smtp_settings({}, FakeSite(), "prod", self.private))
        self.assertEqual(identity.realm_smtp_server(None, "prod"), {})

    def test_prod_partial_inputs_are_rejected(self):
        with self.assertRaisesRegex(ValueError, "smtp_password_file"):
            identity.smtp_settings({"smtp_host": "h", "smtp_port": 587, "smtp_from": "a@b", "smtp_username": "u"}, FakeSite(), "prod", self.private)

    def test_prod_tls_mode_follows_the_port(self):
        password = protected(self.private, "smtp.secret", "s3cret\n")
        base = {"smtp_host": "smtp.school.example", "smtp_from": "lab@school.example", "smtp_username": "lab", "smtp_password_file": str(password)}
        starttls = identity.smtp_settings({**base, "smtp_port": 587}, FakeSite(), "prod", self.private)
        self.assertEqual((starttls["tls"], starttls["password"]), ("starttls", "s3cret"))
        self.assertEqual(identity.realm_smtp_server(starttls, "prod")["starttls"], "true")
        implicit = identity.smtp_settings({**base, "smtp_port": 465}, FakeSite(), "prod", self.private)
        self.assertEqual(identity.realm_smtp_server(implicit, "prod")["ssl"], "true")

    def test_unprotected_password_file_is_rejected(self):
        password = protected(self.private, "smtp.secret", "s3cret")
        password.chmod(0o644)
        config = {"smtp_host": "h", "smtp_port": 587, "smtp_from": "a@b", "smtp_username": "u", "smtp_password_file": str(password)}
        with self.assertRaisesRegex(ValueError, "0600"):
            identity.smtp_settings(config, FakeSite(), "prod", self.private)


class CampusAndRealmTests(unittest.TestCase):
    def test_campus_upstream_absent_partial_and_complete(self):
        self.assertIsNone(identity.campus_upstream({}))
        with self.assertRaisesRegex(ValueError, "campus IdP"):
            identity.campus_upstream({"campus_idp_issuer": "https://idp.example"})
        with tempfile.TemporaryDirectory() as directory:
            secret = protected(directory, "campus.secret", "abc")
            upstream = identity.campus_upstream({"campus_idp_issuer": "https://idp.example/realms/x/", "campus_idp_client_id": "labweaver", "campus_idp_client_secret_file": str(secret),
                                                 "campus_idp_username_claim": "uid", "campus_idp_department_claim": "ou", "campus_idp_staff_type_claim": "type"})
        self.assertEqual(upstream["issuer"], "https://idp.example/realms/x")
        self.assertEqual(upstream["claims"], {"username": "uid", "department": "ou", "staffType": "type"})
        self.assertEqual(upstream["clientSecret"], "abc")

    def test_realm_policy_matches_the_plan_and_keeps_attributes(self):
        policy = identity.realm_policy({"attributes": {"labweaver-managed-by": "v3-bootstrap"}}, {})
        self.assertEqual(policy["passwordPolicy"], "length(10) and notUsername")
        self.assertEqual((policy["failureFactor"], policy["maxFailureWaitSeconds"]), (10, 900))
        self.assertEqual(policy["offlineSessionMaxLifespan"], 90 * 86400)
        self.assertTrue(policy["offlineSessionMaxLifespanEnabled"])
        self.assertFalse(policy["resetPasswordAllowed"])
        self.assertEqual(policy["attributes"]["labweaver-managed-by"], "v3-bootstrap")
        self.assertTrue(identity.realm_policy({}, {"host": "h"})["resetPasswordAllowed"])
        self.assertTrue({"LOGIN", "LOGIN_ERROR", "LOGOUT", "UPDATE_PASSWORD"} <= set(identity.EVENT_TYPES))

    def test_identity_drift_allows_additions_only(self):
        recorded = {"realmId": "r", "clients": {"labweaver-web": "1"}, "users": {"admin": "2"}}
        self.assertFalse(identity.identity_drift(recorded, {"realmId": "r", "clients": {"labweaver-web": "1", "labweaver-pat": "3"}, "users": {"admin": "2"}}))
        self.assertTrue(identity.identity_drift(recorded, {"realmId": "r", "clients": {"labweaver-web": "9"}, "users": {"admin": "2"}}))
        self.assertTrue(identity.identity_drift(recorded, {"realmId": "r", "clients": {}, "users": {"admin": "2"}}))

    def test_mock_users_carry_campus_attributes(self):
        users = identity.mock_users()["users"]
        self.assertEqual(len(users), 2)
        for user in users:
            self.assertEqual(set(user["attributes"]), {"studentNumber", "department", "staffType"})
        self.assertEqual(len({user["attributes"]["studentNumber"] for user in users}), 2)

    def test_profile_declares_campus_attributes_and_relaxes_last_name(self):
        profile = {"attributes": [{"name": "username"}, {"name": "firstName", "required": {"roles": ["user"]}}, {"name": "lastName", "required": {"roles": ["user"]}}]}
        writes = []
        def http(url, method="GET", body=None, token=None):
            if method == "PUT":
                writes.append(body)
                return None
            return json.loads(json.dumps(writes[-1] if writes else profile))
        identity.ensure_profile_attributes(http, "https://kc/admin/realms/lw-dev", "t", identity.CAMPUS_ATTRIBUTES, optional=("lastName",))
        attributes = {attribute["name"]: attribute for attribute in writes[0]["attributes"]}
        self.assertNotIn("required", attributes["lastName"])
        self.assertIn("required", attributes["firstName"])
        self.assertEqual(attributes["staffType"]["permissions"], {"view": ["admin"], "edit": ["admin"]})
        identity.ensure_profile_attributes(http, "https://kc/admin/realms/lw-dev", "t", identity.CAMPUS_ATTRIBUTES, optional=("lastName",))
        self.assertEqual(len(writes), 1)


if __name__ == "__main__":
    unittest.main()
