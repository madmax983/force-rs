-- Finds the latest journal row of one record.
--
-- The Composite Graph apply lane reads a parent's latest Postgres change
-- when the parent has no Salesforce ID yet, and the planner reads the
-- journal row that the sync link's payload hash names.
create index if not exists sync_journal_key_idx
    on sync_journal(tenant, object_name, external_id, journal_id desc);

insert into force_sync_schema_migrations (version)
values (4)
on conflict (version) do nothing;
