-- Personal access tokens: only the SHA-256 of the `lwpat_` secret is kept; the offline
-- refresh credential and the one-time reveal copy are session-keyring ciphertext.
CREATE TABLE access.personal_tokens(
    id uuid PRIMARY KEY,
    issuer text NOT NULL,
    subject text NOT NULL,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 120),
    token_sha256 text NOT NULL UNIQUE,
    encrypted_refresh bytea,
    key_id text,
    encrypted_reveal bytea,
    expires_at timestamptz(3) NOT NULL,
    last_used_at timestamptz(3),
    revoked_at timestamptz(3),
    created_at timestamptz(3) NOT NULL DEFAULT now(),
    CHECK ((encrypted_refresh IS NULL) = (key_id IS NULL)),
    CHECK (encrypted_reveal IS NULL OR encrypted_refresh IS NOT NULL)
);
CREATE INDEX personal_tokens_owner ON access.personal_tokens(issuer, subject, created_at DESC);
-- Worker: revoked or expired grants whose provider credential still needs revoking.
CREATE INDEX personal_tokens_pending_revocation ON access.personal_tokens(expires_at) WHERE encrypted_refresh IS NOT NULL;
-- A login transaction never completes a token grant, and the reverse.
ALTER TABLE access.oidc_transactions ADD COLUMN purpose text NOT NULL DEFAULT 'login' CHECK (purpose IN ('login', 'personal_token'));
