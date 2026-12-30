-- When each document was last put or seen, for the sweep of a sync. A row of its own, because a sync
-- refreshes it for every document it finds unchanged: that must not rewrite the wide `documents`
-- rows. Logged, unlike `plugin_inventory`: a sync that lost its sightings would delete everything.

-- Up front, because a put in flight that still writes `documents` would deadlock with the weaker
-- lock `references` takes and the stronger one `drop column` needs.
lock table documents in access exclusive mode;

create table document_sightings (
    document_id uuid primary key references documents on delete cascade,
    seen_at     timestamptz not null
);
insert into document_sightings (document_id, seen_at) select id, seen_at from documents;
alter table documents drop column seen_at;
