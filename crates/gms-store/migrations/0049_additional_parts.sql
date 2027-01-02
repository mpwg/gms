-- SPDX-License-Identifier: AGPL-3.0-or-later

-- A continuation uses the scanned file's ID as its public video ID.
-- Both ends of the relationship must belong to the same cut.
CREATE TABLE gms_additional_parts (
    item_id uuid NOT NULL,
    edition_id uuid NOT NULL,
    primary_file_id uuid NOT NULL,
    file_id uuid PRIMARY KEY CHECK (
        file_id <> primary_file_id AND file_id <> '00000000-0000-0000-0000-000000000000'
    ),
    position bigint NOT NULL CHECK (position > 0),
    name text NOT NULL CHECK (btrim(name) <> ''),
    UNIQUE (primary_file_id, edition_id, position),
    FOREIGN KEY (item_id, edition_id) REFERENCES editions(item_id, id) ON DELETE CASCADE,
    FOREIGN KEY (edition_id, primary_file_id) REFERENCES edition_files ON DELETE CASCADE,
    FOREIGN KEY (edition_id, file_id) REFERENCES edition_files ON DELETE CASCADE
);

-- A cascading delete of the opening file must not turn its continuations
-- into standalone movies. A whole-edition delete leaves no links to retire.
CREATE FUNCTION gms_retire_orphan_part() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS (
        SELECT FROM edition_files
        WHERE edition_id=OLD.edition_id AND file_id=OLD.primary_file_id
    ) THEN
        UPDATE edition_files SET retired=true
        WHERE edition_id=OLD.edition_id AND file_id=OLD.file_id AND NOT retired;
    END IF;
    RETURN OLD;
END;
$$;

CREATE TRIGGER retire_orphan_part AFTER DELETE ON gms_additional_parts
    FOR EACH ROW EXECUTE FUNCTION gms_retire_orphan_part();

-- Check ambiguity again on reads. A later import can attach the same
-- original to another item or cut without removing this assignment.
CREATE VIEW gms_part_sources AS
    SELECT e.item_id, e.name, e.library_id, a.edition_id, a.file_id,
           NOT EXISTS (
               SELECT FROM gms_active_files other
               WHERE other.file_id=a.file_id AND other.edition_id<>a.edition_id
           ) AS unambiguous,
           NOT EXISTS (SELECT FROM items i WHERE i.id=a.file_id) AS free_video_id
    FROM editions e
    JOIN gms_active_files a ON a.edition_id=e.id
    JOIN media_files f ON f.id=a.file_id
    WHERE e.item_kind='movie' AND f.available AND NOT f.needs_review
      AND f.fs_device IS NOT NULL AND gms_resume_container(f.relative_path) IS NOT NULL;

CREATE FUNCTION gms_playable_parts(actor uuid, movie uuid)
    RETURNS TABLE(file_id uuid, name text, "position" bigint)
    LANGUAGE sql STABLE STRICT
    BEGIN ATOMIC
        WITH first_file AS (
            SELECT s.* FROM gms_part_sources s
            JOIN gms_readable_libraries(actor) l ON l.id=s.library_id
            WHERE s.item_id=movie
              AND NOT EXISTS (SELECT FROM gms_additional_parts p WHERE p.file_id=s.file_id)
            ORDER BY s.name, s.edition_id, s.file_id LIMIT 1
        ), playable AS (
            SELECT p.file_id, p.name, p.position, row_number() OVER (ORDER BY p.position) AS ordinal
            FROM first_file f
            JOIN gms_additional_parts p ON p.edition_id=f.edition_id AND p.primary_file_id=f.file_id
            JOIN gms_part_sources s ON s.edition_id=p.edition_id AND s.file_id=p.file_id
            WHERE f.unambiguous AND s.unambiguous AND s.free_video_id
        )
        -- After a gap no later position can match its ordinal.
        SELECT p.file_id, p.name, p.position FROM playable p WHERE p.position=p.ordinal;
    END;
