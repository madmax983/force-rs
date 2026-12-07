-- Parents that a Composite Graph apply writes on behalf of a child task.
--
-- A graph upserts parent records that have their own apply tasks. While the
-- claiming task is leased, apply tasks of a claimed record defer, so a
-- parent's own apply cannot run between the graph's prepare and finalize.
create table if not exists sync_graph_claim (
    tenant text not null,
    object_name text not null,
    external_id text not null,
    claimer_task_id bigint not null,
    created_at timestamptz not null default now(),
    primary key (tenant, object_name, external_id)
);

create index if not exists sync_graph_claim_claimer_idx
    on sync_graph_claim(claimer_task_id);

insert into force_sync_schema_migrations (version)
values (5)
on conflict (version) do nothing;
