-- Secrets never enter operation JSON, audit projections or mutation receipts.
ALTER TABLE platform.operations
 ADD COLUMN credential_ciphertext bytea,
 ADD COLUMN credential_key_id text,
 ADD COLUMN credential_delivered_at timestamptz(3),
 ADD CONSTRAINT operation_credential_pair CHECK ((credential_ciphertext IS NULL) = (credential_key_id IS NULL)),
 ADD CONSTRAINT operation_credential_delivery CHECK (credential_delivered_at IS NULL OR credential_ciphertext IS NULL);
