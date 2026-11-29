-- The audit log, the console event outbox and the `discarded` mark of a request (domain model
-- sections 2 and 8). Every request status change appends one `audit_log` row and one `events`
-- row in the transaction of the change.
--
-- `discarded` is not in the domain model's column list: the state machine says a discarded
-- request cannot be retried, and `cancelled` alone does not say whether it was discarded
-- (inconsistency I-41).

alter table requests add column discarded boolean not null default false;
alter table requests add constraint requests_discarded_is_cancelled
    check (not discarded or status = 'cancelled');

create table audit_log (
    id           bigserial   primary key,
    actor        text        not null check (actor <> ''),
    action       text        not null check (action <> ''),
    target_type  text        not null check (target_type <> ''),
    target_id    uuid        not null,
    details      jsonb       not null default '{}'::jsonb,
    job_id       uuid,
    at           timestamptz not null
);
create index audit_log_by_target on audit_log (target_type, target_id, id);

create function audit_log_guard() returns trigger language plpgsql as $$
begin
    if tg_op = 'DELETE' and old.at < now() - interval '1 year' then
        return old;
    end if;
    raise exception 'audit_log is insert-only';
end;
$$;
create trigger audit_log_immutable before update or delete on audit_log
    for each row execute function audit_log_guard();

create table events (
    id          bigserial   primary key,
    type        text        not null check (type <> ''),
    request_id  uuid,
    payload     jsonb       not null default '{}'::jsonb,
    created_at  timestamptz not null
);
create index events_by_age on events (created_at);
