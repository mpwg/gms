-- SPDX-License-Identifier: AGPL-3.0-or-later

ALTER TABLE libraries ADD UNIQUE (id, kind);

CREATE TABLE items (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('movie', 'series', 'season', 'episode')),
    name text NOT NULL CHECK (btrim(name) <> ''),
    parent_id uuid,
    index_number integer CHECK (index_number >= 0),
    CHECK ((parent_id IS NOT NULL) = (kind IN ('season', 'episode'))),
    CHECK ((index_number IS NOT NULL) = (parent_id IS NOT NULL)),
    -- Include the expected kinds in the keys so a child cannot change
    -- library, attach to another level of the tree or form a cycle.
    parent_kind text GENERATED ALWAYS AS (
        CASE kind WHEN 'season' THEN 'series' WHEN 'episode' THEN 'season' END
    ) STORED,
    library_kind text GENERATED ALWAYS AS (
        CASE kind WHEN 'movie' THEN 'movies' ELSE 'shows' END
    ) STORED,
    FOREIGN KEY (library_id, library_kind) REFERENCES libraries(id, kind) ON DELETE CASCADE,
    FOREIGN KEY (library_id, parent_id, parent_kind) REFERENCES items(library_id, id, kind) ON DELETE CASCADE,
    UNIQUE (parent_id, index_number),
    UNIQUE (library_id, id, kind)
);

CREATE TABLE editions (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    item_id uuid NOT NULL,
    item_kind text NOT NULL CHECK (item_kind IN ('movie', 'episode')),
    name text NOT NULL CHECK (btrim(name) <> ''),
    FOREIGN KEY (library_id, item_id, item_kind) REFERENCES items(library_id, id, kind) ON DELETE CASCADE,
    UNIQUE (item_id, name),
    UNIQUE (library_id, id)
);

CREATE TABLE media_roots (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL REFERENCES libraries ON DELETE CASCADE,
    path text NOT NULL UNIQUE CHECK (
        path LIKE '/%' AND path !~ '(^|/)[.]{1,2}(/|$)|//|/$|\\'
    ),
    UNIQUE (library_id, id)
);

CREATE TABLE media_files (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    root_id uuid NOT NULL,
    relative_path text NOT NULL CHECK (
        relative_path <> '' AND relative_path !~ '^/|^[A-Za-z]:|(^|/)[.]{1,2}(/|$)|//|/$|\\'
    ),
    available boolean NOT NULL DEFAULT true,
    FOREIGN KEY (library_id, root_id) REFERENCES media_roots(library_id, id) ON DELETE CASCADE,
    UNIQUE (library_id, id)
);

-- A replacement may occupy the old path without acquiring the missing
-- file's identity or edition links.
CREATE UNIQUE INDEX media_files_location ON media_files(root_id, relative_path) WHERE available;

CREATE TABLE edition_files (
    library_id uuid NOT NULL,
    edition_id uuid NOT NULL,
    file_id uuid NOT NULL,
    PRIMARY KEY (edition_id, file_id),
    FOREIGN KEY (library_id, edition_id) REFERENCES editions(library_id, id) ON DELETE CASCADE,
    FOREIGN KEY (library_id, file_id) REFERENCES media_files(library_id, id) ON DELETE CASCADE
);

CREATE INDEX edition_files_by_file ON edition_files(file_id);

CREATE TABLE tracks (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    file_id uuid NOT NULL REFERENCES media_files ON DELETE CASCADE,
    number bigint NOT NULL CHECK (number >= 0),
    kind text NOT NULL CHECK (kind IN ('video', 'audio', 'subtitle', 'other')),
    codec text,
    profile text,
    language text,
    name text,
    enabled boolean,
    original boolean,
    is_default boolean,
    forced boolean,
    width bigint CHECK (width > 0),
    height bigint CHECK (height > 0),
    UNIQUE (file_id, number)
);

CREATE TABLE external_ids (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    item_id uuid NOT NULL,
    source text NOT NULL CHECK (btrim(source) <> ''),
    instance text NOT NULL CHECK (btrim(instance) <> ''),
    kind text NOT NULL,
    external_id text NOT NULL CHECK (btrim(external_id) <> ''),
    FOREIGN KEY (library_id, item_id, kind) REFERENCES items(library_id, id, kind) ON DELETE CASCADE,
    UNIQUE (library_id, source, instance, kind, external_id)
);

CREATE INDEX external_ids_by_item ON external_ids(item_id);
