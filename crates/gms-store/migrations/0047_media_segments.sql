-- SPDX-License-Identifier: AGPL-3.0-or-later

-- A file can carry multiple episodes. Replacing a file or choosing a
-- different cut must not transfer its timestamps to another timeline.
CREATE TABLE media_segments (
    id uuid PRIMARY KEY CHECK (id <> '00000000-0000-0000-0000-000000000000'),
    item_id uuid NOT NULL,
    edition_id uuid NOT NULL,
    file_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('unknown','commercial','preview','recap','outro','intro')),
    start_ticks bigint NOT NULL CHECK (start_ticks >= 0),
    end_ticks bigint NOT NULL CHECK (end_ticks > start_ticks),
    FOREIGN KEY (item_id, edition_id) REFERENCES editions(item_id, id) ON DELETE CASCADE,
    FOREIGN KEY (edition_id, file_id) REFERENCES edition_files ON DELETE CASCADE,
    UNIQUE (edition_id, file_id, start_ticks, end_ticks, kind)
);

-- Both reads and imports require an active, scanned Direct Play source.
CREATE VIEW gms_segment_sources AS
    SELECT e.item_id, e.name, a.edition_id, a.file_id, f.duration_ns / 100 AS runtime_ticks
    FROM media_files f
    JOIN gms_active_files a ON a.file_id=f.id
    JOIN editions e ON e.id=a.edition_id
    WHERE f.available AND NOT f.needs_review AND f.fs_device IS NOT NULL
      AND gms_resume_container(f.relative_path) IS NOT NULL;
