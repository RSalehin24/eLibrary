-- Where catalog stands in identity's event feed (D-138): `user.deleted` erases the user's shelf,
-- saved filters and Kindle request history. One row, moved in the transaction of the page it covers.
create table account_event_cursor (
    source     text        primary key check (source = 'identity'),
    cursor     bigint      not null check (cursor >= 0),
    updated_at timestamptz not null
);
