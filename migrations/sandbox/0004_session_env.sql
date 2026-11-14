-- Session env: plain values are readable; secretEnv keeps only HMAC-SHA256(key, value) per
-- name (binding reuse comparison and the operation intent). Clear secret values exist only
-- as one AEAD payload (associated data = sandbox ID) until Resource accepts the create.
ALTER TABLE sandbox.sessions
    ADD COLUMN env jsonb NOT NULL DEFAULT '{}',
    ADD COLUMN secret_env_hmac jsonb NOT NULL DEFAULT '{}';
CREATE TABLE sandbox.secret_env(
    sandbox_id uuid PRIMARY KEY REFERENCES sandbox.sessions(id),
    key_id text NOT NULL,
    payload bytea NOT NULL,
    created_at timestamptz(3) NOT NULL DEFAULT now()
);
-- Usage windows count executions per session by creation time.
CREATE INDEX execution_bindings_window ON sandbox.execution_bindings(sandbox_id, created_at);
