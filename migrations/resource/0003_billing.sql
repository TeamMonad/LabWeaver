-- Additive billing authority. Baseline tables remain the public identities.
ALTER TABLE resource.usage_intervals ADD COLUMN created_at timestamptz(3) NOT NULL DEFAULT now();
ALTER TABLE resource.usage_intervals ADD COLUMN resource_uid text NOT NULL DEFAULT '';
ALTER TABLE resource.usage_intervals ADD COLUMN allocated numeric(38,6);
ALTER TABLE resource.usage_intervals ADD COLUMN settled boolean NOT NULL DEFAULT false;
ALTER TABLE resource.usage_intervals ADD CONSTRAINT usage_duration CHECK(ends_at>starts_at);
ALTER TABLE resource.usage_intervals ADD CONSTRAINT usage_allocation CHECK((measurement_status='known' AND allocated IS NOT NULL AND allocated>=0) OR (measurement_status='measurement_unknown' AND allocated IS NULL));
CREATE UNIQUE INDEX usage_native_identity ON resource.usage_intervals(resource_uid,incarnation,sequence,meter,resource_class);
ALTER TABLE resource.usage_intervals DROP CONSTRAINT usage_intervals_resource_id_incarnation_sequence_meter_key;
CREATE UNIQUE INDEX usage_resource_sequence ON resource.usage_intervals(resource_id,resource_uid,incarnation,sequence,meter,resource_class);
ALTER TABLE resource.rate_versions ADD CONSTRAINT rate_meter CHECK(meter IN ('vcpu_hour','gib_memory_hour','gib_storage_hour','gpu_hour') AND unit=meter);
ALTER TABLE resource.rate_versions ADD CONSTRAINT rate_class CHECK((meter='gpu_hour' AND resource_class ~ '^gpu:(exclusive|mig|time_slice|vm_passthrough|vm_vgpu):[^:]+$') OR (meter<>'gpu_hour' AND resource_class IN ('container','vm','task','volume')));
ALTER TABLE resource.rate_versions ADD CONSTRAINT rate_window CHECK(effective_until IS NULL OR effective_until>effective_from);
-- Serializes publishers; no extension or mutable rate row is needed.
CREATE TABLE resource.billing_configuration_lock(id boolean PRIMARY KEY CHECK(id));
INSERT INTO resource.billing_configuration_lock VALUES(true);
CREATE UNIQUE INDEX rate_effective_identity ON resource.rate_versions(meter,resource_class,effective_from);
CREATE TABLE resource.billing_observations(resource_id uuid PRIMARY KEY REFERENCES resource.resource_locations(resource_id),resource_uid text NOT NULL,incarnation text NOT NULL,observed_at timestamptz(3) NOT NULL,sequence bigint NOT NULL,allocation jsonb NOT NULL,known boolean NOT NULL);
CREATE TABLE resource.billing_remainders(resource_id uuid NOT NULL,meter text NOT NULL,resource_class text NOT NULL,numerator numeric NOT NULL DEFAULT 0,PRIMARY KEY(resource_id,meter,resource_class));
ALTER TABLE resource.charges ADD COLUMN starts_at timestamptz(3);
ALTER TABLE resource.charges ADD COLUMN ends_at timestamptz(3);
ALTER TABLE resource.charges ADD COLUMN allocated numeric(38,6);
ALTER TABLE resource.billing_observations ADD COLUMN component text NOT NULL DEFAULT 'compute';
ALTER TABLE resource.billing_observations DROP CONSTRAINT billing_observations_pkey;
ALTER TABLE resource.billing_observations ADD PRIMARY KEY(resource_id,component);
ALTER TABLE resource.charges DROP CONSTRAINT charges_interval_id_rate_version_id_key;
CREATE UNIQUE INDEX charge_slice ON resource.charges(interval_id,rate_version_id,starts_at);
ALTER TABLE resource.credit_entries ADD COLUMN actor text;
ALTER TABLE resource.credit_entries ADD COLUMN client_id text;
ALTER TABLE resource.credit_entries ADD COLUMN spent_delta numeric(38,6) NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX reverse_once ON resource.credit_entries(reverses_entry_id) WHERE reverses_entry_id IS NOT NULL;
CREATE UNIQUE INDEX charge_entry_once ON resource.credit_entries(charge_id) WHERE charge_id IS NOT NULL AND kind='charge';
CREATE INDEX usage_keyset ON resource.usage_intervals(project_id,starts_at DESC,id DESC);
CREATE INDEX charges_keyset ON resource.charges(project_id,created_at DESC,id DESC);
CREATE INDEX entries_keyset ON resource.credit_entries(source_project_id,created_at DESC,id DESC);
CREATE FUNCTION resource.immutable_billing_fact() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS $$ BEGIN RAISE EXCEPTION 'immutable billing fact'; END $$;
CREATE TRIGGER immutable_entries BEFORE UPDATE OR DELETE ON resource.credit_entries FOR EACH ROW EXECUTE FUNCTION resource.immutable_billing_fact();
CREATE TRIGGER immutable_charges BEFORE UPDATE OR DELETE ON resource.charges FOR EACH ROW EXECUTE FUNCTION resource.immutable_billing_fact();
CREATE TRIGGER immutable_rates BEFORE UPDATE OR DELETE ON resource.rate_versions FOR EACH ROW EXECUTE FUNCTION resource.immutable_billing_fact();
CREATE TRIGGER immutable_settings BEFORE UPDATE OR DELETE ON resource.billing_settings FOR EACH ROW EXECUTE FUNCTION resource.immutable_billing_fact();
REVOKE UPDATE,DELETE ON resource.credit_entries,resource.charges,resource.rate_versions,resource.billing_settings FROM lw_resource_runtime;
CREATE FUNCTION resource.billing_rate_id(p_meter text,p_class text,p_at timestamptz) RETURNS uuid
LANGUAGE sql STABLE SET search_path=pg_catalog AS $$
 SELECT CASE WHEN effective_until IS NULL OR effective_until>p_at THEN id ELSE NULL END FROM resource.rate_versions
 WHERE meter=p_meter AND resource_class=p_class AND effective_from<=p_at ORDER BY effective_from DESC LIMIT 1
$$;

-- Split on every rate/settings boundary. PostgreSQL NUMERIC avoids a 96-bit
-- client decimal ceiling. Carry the exact numerator (Credits * milliseconds),
-- truncating only when appending a six-decimal ledger amount.
CREATE FUNCTION resource.billing_slices(p_id uuid)
RETURNS TABLE(starts_at timestamptz,ends_at timestamptz,rate_id uuid,enabled boolean,rate numeric)
LANGUAGE sql STABLE SET search_path=pg_catalog AS $$
 WITH u AS (SELECT * FROM resource.usage_intervals WHERE id=p_id),
 boundaries AS (
 SELECT u.starts_at AS t FROM u UNION SELECT u.ends_at FROM u
 UNION SELECT r.effective_from FROM resource.rate_versions r,u WHERE r.meter=u.meter AND r.resource_class=u.resource_class AND r.effective_from>u.starts_at AND r.effective_from<u.ends_at
 UNION SELECT r.effective_until FROM resource.rate_versions r,u WHERE r.meter=u.meter AND r.resource_class=u.resource_class AND r.effective_until>u.starts_at AND r.effective_until<u.ends_at
 UNION SELECT s.effective_from FROM resource.billing_settings s,u WHERE s.effective_from>u.starts_at AND s.effective_from<u.ends_at
 ), segments AS (SELECT t,lead(t) OVER(ORDER BY t) AS e FROM boundaries)
 SELECT segments.t,segments.e,r.id,COALESCE(s.billing_enabled,false),r.credits_per_unit
 FROM segments CROSS JOIN u
 LEFT JOIN resource.rate_versions r ON r.id=resource.billing_rate_id(u.meter,u.resource_class,segments.t)
 LEFT JOIN LATERAL (SELECT * FROM resource.billing_settings s WHERE s.effective_from<=segments.t ORDER BY effective_from DESC,version DESC LIMIT 1) s ON true
 WHERE segments.e IS NOT NULL
$$;

CREATE FUNCTION resource.settle_usage_interval(p_id uuid) RETURNS text
LANGUAGE plpgsql SET search_path=pg_catalog AS $$
DECLARE u resource.usage_intervals%ROWTYPE; s record; carry numeric; numerator numeric; debit numeric(38,6); after_balance numeric(38,6); op uuid; charge uuid;
BEGIN
 SELECT * INTO u FROM resource.usage_intervals WHERE id=p_id FOR UPDATE;
 IF NOT FOUND THEN RETURN 'not_found'; END IF;
 IF u.settled OR u.measurement_status='measurement_unknown' THEN RETURN 'unchanged'; END IF;
 -- Shared lock prevents configuration publication midway through a settlement.
 PERFORM id FROM resource.billing_configuration_lock FOR SHARE;
 IF EXISTS(SELECT 1 FROM resource.billing_slices(p_id) WHERE enabled AND rate_id IS NULL) THEN RETURN 'rate_missing'; END IF;
 INSERT INTO resource.credit_accounts(project_id) VALUES(u.billing_project_id) ON CONFLICT DO NOTHING;
 PERFORM project_id FROM resource.credit_accounts WHERE project_id=u.billing_project_id FOR UPDATE;
 INSERT INTO resource.billing_remainders(resource_id,meter,resource_class) VALUES(u.resource_id,u.meter,u.resource_class) ON CONFLICT DO NOTHING;
 SELECT r.numerator INTO carry FROM resource.billing_remainders r WHERE r.resource_id=u.resource_id AND r.meter=u.meter AND r.resource_class=u.resource_class FOR UPDATE;
 FOR s IN SELECT * FROM resource.billing_slices(p_id) ORDER BY starts_at LOOP
   IF NOT s.enabled THEN CONTINUE; END IF;
   numerator := carry + u.allocated*s.rate*extract(epoch FROM (s.ends_at-s.starts_at))*1000;
   debit := div(numerator*1000000,3600000)/1000000;
   carry := numerator-debit*3600000;
   -- UUIDv7 is supplied by PostgreSQL 17-compatible entropy+timestamp encoding.
   op := (lpad(to_hex(floor(extract(epoch FROM clock_timestamp())*1000)::bigint),12,'0')||'7'||substr(md5(random()::text),1,3)||'8'||substr(md5(random()::text),1,15))::uuid;
   charge := (lpad(to_hex(floor(extract(epoch FROM clock_timestamp())*1000)::bigint),12,'0')||'7'||substr(md5(random()::text),1,3)||'8'||substr(md5(random()::text),1,15))::uuid;
   INSERT INTO resource.operations(operation_id,project_id,actor,client_id,object_id,action,status) VALUES(op,u.project_id,'resource-worker','resource-worker',u.resource_id,'billing.charge','succeeded');
   INSERT INTO resource.charges(id,interval_id,project_id,billing_project_id,rate_version_id,amount,starts_at,ends_at,allocated) VALUES(charge,u.id,u.project_id,u.billing_project_id,s.rate_id,debit,s.starts_at,s.ends_at,u.allocated);
   UPDATE resource.credit_accounts SET balance=balance-debit,spent=spent+debit,revision=revision+1 WHERE project_id=u.billing_project_id RETURNING balance INTO after_balance;
   INSERT INTO resource.credit_entries(id,project_id,source_project_id,charge_id,operation_id,kind,amount,balance_after,reason,spent_delta,actor,client_id) VALUES(op,u.billing_project_id,u.project_id,charge,op,'charge',-debit,after_balance,'observed allocated resource duration',debit,'resource-worker','resource-worker');
 END LOOP;
 UPDATE resource.billing_remainders SET numerator=carry WHERE resource_id=u.resource_id AND meter=u.meter AND resource_class=u.resource_class;
 UPDATE resource.usage_intervals SET settled=true,quantity=trunc(allocated*extract(epoch FROM (ends_at-starts_at))/3600,6) WHERE id=u.id;
 RETURN 'settled';
END $$;
