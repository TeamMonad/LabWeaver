-- M9 site settings: the idle window for course student environments and the flag
-- that records whether an administrator has configured the platform root pool. Both
-- are read by Resource through the existing access-snapshot path, so they live in the
-- same key/value table as the other site settings.
INSERT INTO platform.site_settings(key,value) VALUES
  ('course_idle_seconds','3600'::jsonb),
  ('root_pool_configured','false'::jsonb)
ON CONFLICT (key) DO NOTHING;
