-- M10 access network: Headscale's OIDC policy groups identify users by their
-- email address (Headscale 0.29 requires usernames that contain '@'), so the
-- access snapshot carries the account email alongside the display name.
ALTER TABLE resource.access_subjects ADD COLUMN email text;
