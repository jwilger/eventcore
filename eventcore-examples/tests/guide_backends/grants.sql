-- The privileges "Run on PostgreSQL" and "Project transactionally in
-- PostgreSQL" tell the reader to grant an application role. The test
-- `postgres::an_application_role_needs_only_these_grants` runs this file.

-- ANCHOR: event_store
GRANT SELECT, INSERT, UPDATE ON eventcore_events TO library_app;
GRANT SELECT, INSERT, UPDATE ON eventcore_subscription_versions TO library_app;
GRANT SELECT, INSERT, UPDATE ON eventcore_command_state_snapshots TO library_app;
-- ANCHOR_END: event_store

-- ANCHOR: projection_source
GRANT SELECT, INSERT ON eventcore_projection_delivery TO library_app;
GRANT SELECT, UPDATE ON eventcore_projection_delivery_frontier TO library_app;
-- ANCHOR_END: projection_source

-- ANCHOR: projection_destination
GRANT SELECT, INSERT, UPDATE, DELETE ON eventcore_projection_progress TO library_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON catalog TO library_app;
-- ANCHOR_END: projection_destination

-- ANCHOR: event_store_startup
GRANT SELECT ON eventcore_schema_versions TO library_app;
-- ANCHOR_END: event_store_startup

-- ANCHOR: projection_startup
GRANT SELECT ON eventcore_projection_schema_versions TO library_app;
-- ANCHOR_END: projection_startup
