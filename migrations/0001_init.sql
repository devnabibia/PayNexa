-- One durable record per domain object. seq preserves creation order on reload.
create table records (
    seq   bigserial,
    kind  text  not null,
    id    text  not null,
    org   text  not null,
    doc   jsonb not null,
    primary key (kind, id)
);
create index records_org_kind on records (org, kind, seq);
