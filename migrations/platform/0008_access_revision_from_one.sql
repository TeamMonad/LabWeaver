-- Access revisions start at 1. `since=0` means "nothing applied yet" and always
-- answers a full snapshot, so 0 must never be a revision a consumer can hold:
-- otherwise a consumer that applied the initial full snapshot at revision 0 would
-- be sent a full snapshot again instead of the changes after it.
UPDATE platform.access_state SET revision=1 WHERE revision=0;
ALTER TABLE platform.access_state DROP CONSTRAINT access_state_revision_check,
    ADD CONSTRAINT access_state_revision_check CHECK(revision>=1);
