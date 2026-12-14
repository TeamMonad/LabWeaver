-- Hot-path cleanup and session lookup indexes for access-gateway.
CREATE INDEX IF NOT EXISTS access_oidc_transactions_expires_idx
    ON access.oidc_transactions(expires_at);
CREATE INDEX IF NOT EXISTS access_connection_sessions_session_idx
    ON access.connection_sessions(session_id);
CREATE INDEX IF NOT EXISTS access_connection_sessions_closed_idx
    ON access.connection_sessions(closed_at)
    WHERE closed_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS access_endpoint_handoffs_session_idx
    ON access.endpoint_handoffs(session_id);
