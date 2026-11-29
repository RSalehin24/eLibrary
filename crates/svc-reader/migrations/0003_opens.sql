-- The audit of opens and redemptions (INV-RDR-011, D-40): insert-only, one year of retention,
-- never the ticket secret. `ticket_id` is the non-secret handle identity minted; the book route
-- finds the book and version of a ticket through it.
create table opens (
    id         bigserial   primary key,
    at         timestamptz not null,
    user_id    uuid        not null,
    book_id    uuid        not null,
    version_id uuid        not null,
    ticket_id  uuid,
    outcome    text        not null check (outcome in
        ('ticket_issued', 'redeemed', 'denied', 'copy_unavailable', 'expired')),
    reason     text        check (char_length(reason) <= 100)
);
create index opens_by_user on opens (user_id, at);
create index opens_by_book on opens (book_id, at);
create unique index opens_one_ticket_issue on opens (ticket_id) where outcome = 'ticket_issued';

create function opens_guard() returns trigger language plpgsql as $$
begin
    if tg_op = 'DELETE' and old.at < now() - interval '1 year' then
        return old;
    end if;
    raise exception 'opens is insert-only';
end;
$$;
create trigger opens_immutable before update or delete on opens
    for each row execute function opens_guard();
