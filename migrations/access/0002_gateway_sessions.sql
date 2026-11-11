ALTER TABLE access.browser_sessions ADD COLUMN session_sha256 text UNIQUE;
ALTER TABLE access.browser_sessions ADD COLUMN idle_expires_at timestamptz(3) NOT NULL DEFAULT now();
ALTER TABLE access.browser_sessions ADD COLUMN actor_id uuid;
ALTER TABLE access.browser_sessions ADD COLUMN refresh_until timestamptz(3);
ALTER TABLE access.oidc_transactions ADD COLUMN browser_sha256 text;
-- Handoffs are endpoint facts, not a second terminal/resource authority.
ALTER TABLE access.endpoint_handoffs ADD COLUMN issuer text;
ALTER TABLE access.endpoint_handoffs ADD COLUMN subject_id text;
ALTER TABLE access.endpoint_handoffs ADD COLUMN client_id text;
ALTER TABLE access.endpoint_handoffs ADD COLUMN encrypted_caller bytea;
ALTER TABLE access.endpoint_handoffs ADD COLUMN encryption_key_id text;
CREATE INDEX browser_session_expiry ON access.browser_sessions(expires_at) WHERE revoked_at IS NULL;
CREATE INDEX handoff_expiry ON access.endpoint_handoffs(expires_at) WHERE consumed_at IS NULL;
