CREATE INDEX outbox_events_aggregate_type_lookup ON outbox_events (aggregate_id, event_type);
