-- What the reader knows of an account from identity's events (D-138). `active` is false from
-- `user.disabled` until a later `grant.changed` (identity re-enabling an account raises the grant
-- version and says so with that event); it is a flag for operators and never grants anything:
-- identity decides every read. `deleted_at` is the tombstone of `user.deleted`: the user's
-- reading data is gone and no personal row can be written for that id again.
create table reader_users (
    user_id       uuid        primary key,
    active        boolean     not null default true,
    grant_version bigint      not null default 0 check (grant_version >= 0),
    deleted_at    timestamptz,
    updated_at    timestamptz not null
);
