-- "My Books" and saved filters (catalog domain model, "Tables: shelf, saved filters"). Rows hold
-- only the user id and public references; a shelf never grants access (INV-CAT-025).

create table shelf_entries (
    user_id  uuid        not null,
    book_id  uuid        not null references books (id),
    added_at timestamptz not null,
    primary key (user_id, book_id)
);
create index shelf_entries_by_user on shelf_entries (user_id, added_at desc, book_id);

create table saved_filters (
    id         uuid        primary key,
    user_id    uuid        not null,
    name       text        not null check (char_length(name) between 1 and 100),
    query      jsonb       not null,
    created_at timestamptz not null,
    unique (user_id, name)
);
