-- Served EPUB files (domain model, `download_log`): one row per download a user received, written
-- in the same transaction as its audit row before the first byte is sent (INV-CAT-023, 031).
-- The internal kinds are for reader's and notify's fetches; this stage writes only `download`.

create table download_log (
    id         bigserial primary key,
    user_id    uuid,
    book_id    uuid        not null references books (id),
    version_id uuid        not null references book_versions (id),
    at         timestamptz not null,
    kind       text        not null check (kind in ('download', 'kindle_internal', 'reader_internal')),
    -- why: a user download always has its user; an internal fetch may have none.
    check (kind <> 'download' or user_id is not null)
);
create index download_log_by_user on download_log (user_id, at);

-- Insert-only like `audit_log`: only rows older than the one-year retention may be deleted.
create function download_log_guard() returns trigger language plpgsql as $$
begin
    if tg_op = 'DELETE' and old.at < now() - interval '1 year' then
        return old;
    end if;
    raise exception 'download_log is insert-only';
end;
$$;
create trigger download_log_immutable before update or delete on download_log
    for each row execute function download_log_guard();
