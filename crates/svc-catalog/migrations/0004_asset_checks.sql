-- The verify job's findings (files.md, INV-CAT-020, 021). Assets are write-once, so each check
-- lands here: one row per asset, overwritten by the next check of that asset.
create table asset_checks (
    asset_id   uuid        primary key references assets (id) on delete cascade,
    checked_at timestamptz not null,
    outcome    text        not null check (outcome in ('intact', 'missing', 'altered', 'unreadable'))
);
create index asset_checks_by_time on asset_checks (checked_at);

-- why: the orphan sweep asks, per batch of old blobs, which hashes a row still names.
create index assets_by_sha256 on assets (sha256);

-- A version with a missing or altered file must not be restored or served as complete; restore
-- and any re-publish check this view (files.md).
create view blocked_versions as
    select distinct a.version_id
    from assets a
    join asset_checks c on c.asset_id = a.id
    where c.outcome <> 'intact';
