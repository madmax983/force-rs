-- Postgres journal rows that a Composite Graph apply wrote for a parent.
--
-- A graph folds a parent's pending Postgres changes into one write. The
-- parent's own apply tasks for those rows must then make no call. Only rows
-- recorded here are skipped: a link cursor cannot stand in for this, because
-- an ordinary apply of a later change, or a Salesforce projection, moves it
-- without applying the rows before it.
create table if not exists sync_graph_folded (
    journal_id bigint primary key,
    created_at timestamptz not null default now()
);

insert into force_sync_schema_migrations (version)
values (6)
on conflict (version) do nothing;
