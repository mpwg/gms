-- SPDX-License-Identifier: AGPL-3.0-or-later

CREATE TABLE managed_instances (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    service text NOT NULL CHECK (service IN ('radarr','sonarr')),
    library_kind text GENERATED ALWAYS AS (
        CASE service WHEN 'radarr' THEN 'movies' ELSE 'shows' END
    ) STORED,
    FOREIGN KEY (library_id,library_kind) REFERENCES libraries(id,kind) ON DELETE CASCADE,
    UNIQUE (library_id,id)
);

CREATE TABLE managed_roots (
    library_id uuid NOT NULL,
    instance_id uuid NOT NULL,
    root_id uuid NOT NULL,
    remote text NOT NULL CHECK (
        remote LIKE '/%' AND remote !~ '(^|/)[.]{1,2}(/|$)|//|/$|\\|[[:cntrl:]]'
    ),
    FOREIGN KEY (library_id,instance_id) REFERENCES managed_instances(library_id,id) ON DELETE CASCADE,
    FOREIGN KEY (library_id,root_id) REFERENCES media_roots(library_id,id) ON DELETE CASCADE,
    PRIMARY KEY (instance_id,remote),
    UNIQUE (instance_id,root_id)
);

-- A Sonarr file can legitimately appear on several episodes. Only one
-- current source per managed item and instance is authoritative.
CREATE TABLE managed_sources (
    library_id uuid NOT NULL,
    instance_id uuid NOT NULL,
    item_id uuid NOT NULL,
    edition_id uuid NOT NULL,
    file_id uuid NOT NULL,
    remote_file_id integer NOT NULL CHECK (remote_file_id > 0),
    FOREIGN KEY (library_id,instance_id) REFERENCES managed_instances(library_id,id) ON DELETE CASCADE,
    FOREIGN KEY (library_id,edition_id) REFERENCES editions(library_id,id) ON DELETE CASCADE,
    FOREIGN KEY (item_id,edition_id) REFERENCES editions(item_id,id) ON DELETE CASCADE,
    FOREIGN KEY (edition_id,file_id) REFERENCES edition_files(edition_id,file_id) ON DELETE CASCADE,
    PRIMARY KEY (instance_id,item_id),
    UNIQUE (edition_id,file_id)
);

CREATE INDEX managed_sources_by_file ON managed_sources(file_id);
