-- SPDX-License-Identifier: AGPL-3.0-or-later

-- The delete route has no source ID. Reserve a disjoint range for persistent
-- uploads, so a stale request cannot address another track after replacement.
ALTER TABLE subtitle_indices ADD CHECK (stream_index < 1073741824);

CREATE TABLE subtitle_uploads (
    stream_index integer GENERATED ALWAYS AS IDENTITY (MINVALUE 1073741824 NO CYCLE) PRIMARY KEY,
    item_id uuid NOT NULL,
    edition_id uuid NOT NULL,
    file_id uuid NOT NULL,
    language text NOT NULL CHECK (octet_length(language) BETWEEN 2 AND 7),
    format text NOT NULL CHECK (format IN ('srt','ass','vtt')),
    forced boolean NOT NULL,
    hearing_impaired boolean NOT NULL,
    payload bytea NOT NULL CHECK (octet_length(payload) BETWEEN 1 AND 8388608),
    FOREIGN KEY (item_id, edition_id) REFERENCES editions(item_id, id) ON DELETE CASCADE,
    FOREIGN KEY (edition_id, file_id) REFERENCES edition_files ON DELETE CASCADE
);

CREATE INDEX subtitle_uploads_source ON subtitle_uploads(file_id, item_id, edition_id);

-- Keep a retired file's uploads private. The same file can serve several
-- episodes, but two cuts of one episode with the same source ID are ambiguous.
CREATE VIEW gms_active_subtitle_uploads AS
    SELECT u.*, i.library_id
    FROM subtitle_uploads u
    JOIN gms_segment_sources s USING (item_id, edition_id, file_id)
    JOIN items i ON i.id=u.item_id
    WHERE NOT EXISTS (
        SELECT FROM gms_segment_sources other
        WHERE other.item_id=u.item_id AND other.file_id=u.file_id
          AND other.edition_id<>u.edition_id
    );
