-- Hold reconciliation only visits live approvals and the particular IDs
-- of deployments present in the stage's reservations namespace.
CREATE INDEX reservations_live ON resource.reservations(id)
    WHERE status IN ('approved','active');
CREATE INDEX reservations_history ON resource.reservations(created_at DESC,id DESC);
