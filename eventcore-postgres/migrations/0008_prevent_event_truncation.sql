-- TRUNCATE never fires the row-level DELETE trigger. Use the same refusal
-- for the entire statement, including when the table is reached by CASCADE.
CREATE TRIGGER eventcore_prevent_truncate_trigger
    BEFORE TRUNCATE ON eventcore_events
    FOR EACH STATEMENT
    EXECUTE FUNCTION eventcore_prevent_delete();
