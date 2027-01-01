-- SPDX-License-Identifier: AGPL-3.0-or-later

CREATE TABLE collections (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    name text NOT NULL CHECK (btrim(name) <> ''),
    locked boolean NOT NULL
);

CREATE TABLE collection_members (
    collection_id uuid NOT NULL REFERENCES collections ON DELETE CASCADE,
    library_id uuid NOT NULL,
    item_id uuid NOT NULL,
    item_kind text NOT NULL CHECK (item_kind IN ('movie', 'series')),
    position bigint GENERATED ALWAYS AS IDENTITY,
    PRIMARY KEY (collection_id, item_id),
    FOREIGN KEY (library_id, item_id, item_kind) REFERENCES items(library_id, id, kind) ON DELETE CASCADE
);

CREATE INDEX collection_members_by_item ON collection_members(item_id, collection_id);
