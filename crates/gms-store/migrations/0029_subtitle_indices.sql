-- SPDX-License-Identifier: AGPL-3.0-or-later

-- An old delivery URL must never start serving a different language
-- after a sidecar is removed. Retain the index, never the file contents.
CREATE TABLE subtitle_indices (
    file_id uuid NOT NULL REFERENCES media_files ON DELETE CASCADE,
    name text NOT NULL CHECK (
        octet_length(name) BETWEEN 1 AND 1024
        AND name NOT IN ('.','..') AND name !~ '[/\\[:cntrl:]]'
    ),
    stream_index integer NOT NULL CHECK (stream_index >= 0),
    PRIMARY KEY (file_id, name),
    UNIQUE (file_id, stream_index)
);
