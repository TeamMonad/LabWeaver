CREATE TABLE platform.node_operations (
    preview_id uuid NOT NULL,
    version integer NOT NULL CHECK (version > 0),
    issuer text NOT NULL,
    subject text NOT NULL,
    client_id text NOT NULL,
    request_key text NOT NULL,
    node text NOT NULL,
    request jsonb NOT NULL,
    receipt jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (preview_id, version),
    UNIQUE (issuer, subject, client_id, request_key)
);

-- Disruptive announcements are public immediately, including before starts_at.
-- Only new publications qualify. An edit or withdrawal invalidates the proof.
CREATE TABLE platform.node_notice_publications (
    announcement_id uuid PRIMARY KEY REFERENCES platform.announcements(id) ON DELETE CASCADE,
    published_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE FUNCTION platform.track_node_notice() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        DELETE FROM platform.node_notice_publications WHERE announcement_id=OLD.id;
    ELSIF NEW.disruptive AND NEW.withdrawn_at IS NULL AND NEW.emergency_reason IS NULL THEN
        INSERT INTO platform.node_notice_publications(announcement_id) VALUES(NEW.id);
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER track_node_notice AFTER INSERT OR UPDATE ON platform.announcements
    FOR EACH ROW EXECUTE FUNCTION platform.track_node_notice();
