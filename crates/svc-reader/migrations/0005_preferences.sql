-- Reader preferences, one row per user (D-48); row-level security like the other personal tables.
create table preferences (
    user_id     uuid         primary key,
    theme       text         not null check (theme in ('system', 'light', 'dark', 'sepia')),
    font_family text         not null check (char_length(font_family) between 1 and 60),
    size        integer      not null check (size between 12 and 40),
    line_height numeric(3,2) not null check (line_height between 1.0 and 3.0),
    margins     text         not null check (margins in ('narrow', 'normal', 'wide')),
    revision    bigint       not null check (revision >= 1),
    updated_at  timestamptz  not null
);

alter table preferences enable row level security;
alter table preferences force row level security;
create policy preferences_owner on preferences
    using (user_id = nullif(current_setting('app.user_id', true), '')::uuid)
    with check (user_id = nullif(current_setting('app.user_id', true), '')::uuid);
