-- EventCore locks the registered streams before validating the append.
-- The unique (stream_id, stream_version) index also protects against racing
-- direct inserts. Reading the latest version needs no row lock or UPDATE grant.
CREATE OR REPLACE FUNCTION eventcore_assign_stream_version()
RETURNS TRIGGER AS $$
DECLARE
    current_max_version BIGINT;
    expected_versions JSONB;
    expected_version BIGINT;
BEGIN
    SELECT COALESCE(MAX(stream_version), 0) INTO current_max_version
    FROM eventcore_events WHERE stream_id = NEW.stream_id;

    expected_versions := NULLIF(current_setting('eventcore.expected_versions', true), '')::JSONB;
    IF expected_versions IS NOT NULL THEN
        expected_version := (expected_versions ->> NEW.stream_id)::BIGINT;
        IF expected_version IS NOT NULL AND expected_version != current_max_version THEN
            RAISE EXCEPTION 'version_conflict: stream "%" expected version %, actual %',
                NEW.stream_id, expected_version, current_max_version
                USING ERRCODE = 'P0001';
        END IF;
        -- Advance the expectation for later rows in the same batch.
        expected_versions := jsonb_set(expected_versions, ARRAY[NEW.stream_id],
                                      to_jsonb(current_max_version + 1));
        PERFORM set_config('eventcore.expected_versions', expected_versions::TEXT, true);
    END IF;
    NEW.stream_version := current_max_version + 1;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
