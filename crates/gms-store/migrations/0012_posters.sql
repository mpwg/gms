-- SPDX-License-Identifier: AGPL-3.0-or-later

-- One original primary image per catalog item, independent of file paths.
CREATE TABLE item_posters (
    item_id uuid PRIMARY KEY REFERENCES items ON DELETE CASCADE,
    format text NOT NULL,
    data bytea NOT NULL CHECK (octet_length(data) BETWEEN 1 AND 8388608),
    CHECK (
        (format = 'png' AND substring(data FROM 1 FOR 8) = decode('89504e470d0a1a0a','hex'))
        OR (format = 'jpeg' AND substring(data FROM 1 FOR 3) = decode('ffd8ff','hex'))
    )
);
