-- The gateway refuses every request of a disabled account from the moment Supervisor
-- commits the disable, on every replica, through this narrow read-only view.
-- Supervisor stays the only writer of platform.accounts.
CREATE VIEW platform.disabled_accounts AS SELECT issuer,subject FROM platform.accounts WHERE status='disabled';
GRANT USAGE ON SCHEMA platform TO lw_access_runtime;
GRANT SELECT ON platform.disabled_accounts TO lw_access_runtime;
