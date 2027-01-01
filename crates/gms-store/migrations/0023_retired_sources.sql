-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Withdrawing an assignment must not cascade through playback_sessions.
-- The same file can still be active on a different episode.
ALTER TABLE edition_files ADD COLUMN retired boolean NOT NULL DEFAULT false;

-- A report from before withdrawal must stay stale even if the source
-- becomes available again. Other episodes sharing the file keep playing.
CREATE FUNCTION gms_retire_playback() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE playback_sessions SET state='superseded'
      WHERE edition_id=NEW.edition_id AND file_id=NEW.file_id AND state='active';
    RETURN NEW;
END;
$$;

CREATE TRIGGER retire_playback AFTER UPDATE OF retired ON edition_files
    FOR EACH ROW WHEN (NEW.retired AND NOT OLD.retired)
    EXECUTE FUNCTION gms_retire_playback();

-- Early imports kept generated links when replacing a managed file.
-- Limit the repair to their exact naming scheme and managed items.
UPDATE edition_files f SET retired=true
FROM editions e
WHERE e.id=f.edition_id AND e.name='Source ' || replace(f.file_id::text, '-', '')
  AND EXISTS (SELECT FROM managed_sources m WHERE m.item_id=e.item_id)
  AND NOT EXISTS (SELECT FROM managed_sources m
                  WHERE m.edition_id=e.id AND m.file_id=f.file_id);

CREATE VIEW gms_active_files AS
    SELECT library_id, edition_id, file_id FROM edition_files WHERE NOT retired;

-- A remote file ID or a matching title alone cannot identify a cut.
-- Persist each explicit confirmation against the scanned file's identity.
CREATE TABLE confirmed_cuts (
    library_id uuid NOT NULL,
    instance_id uuid NOT NULL,
    item_id uuid NOT NULL,
    file_id uuid NOT NULL,
    edition_id uuid NOT NULL,
    PRIMARY KEY (instance_id, item_id, file_id),
    FOREIGN KEY (library_id, instance_id) REFERENCES managed_instances(library_id, id) ON DELETE CASCADE,
    FOREIGN KEY (library_id, edition_id) REFERENCES editions(library_id, id) ON DELETE CASCADE,
    FOREIGN KEY (item_id, edition_id) REFERENCES editions(item_id, id) ON DELETE CASCADE,
    FOREIGN KEY (edition_id, file_id) REFERENCES edition_files ON DELETE CASCADE
);

CREATE OR REPLACE FUNCTION gms_available_items(actor uuid)
    RETURNS SETOF items
    LANGUAGE sql STABLE
    BEGIN ATOMIC
        SELECT i.* FROM gms_readable_libraries(actor) l
        JOIN items i ON i.library_id = l.id
        WHERE EXISTS (
            SELECT FROM (
                SELECT i.id
                UNION ALL
                SELECT id FROM items WHERE parent_id = i.id AND i.kind = 'season'
                UNION ALL
                SELECT ep.id FROM items s JOIN items ep ON ep.parent_id = s.id
                WHERE s.parent_id = i.id AND i.kind = 'series'
            ) leaf
            JOIN editions e ON e.item_id = leaf.id
            JOIN gms_active_files ef ON ef.edition_id = e.id
            JOIN media_files f ON f.id = ef.file_id AND f.available AND NOT f.needs_review
        );
    END;

-- Select the last report before checking visibility. Retiring one source
-- must not expose an older position from a different file.
CREATE OR REPLACE FUNCTION gms_current_positions(actor uuid, requested uuid[])
    RETURNS TABLE(item_id uuid, edition_id uuid, file_id uuid, position_ticks bigint, confirmation bigint)
    LANGUAGE sql STABLE
    BEGIN ATOMIC
        WITH latest AS (
            SELECT DISTINCT ON (p.edition_id)
                   p.item_id, p.edition_id, p.file_id, p.confirmation,
                   CASE WHEN p.reset_resume THEN 0 ELSE p.position_ticks END AS ticks
            FROM playback_sessions p JOIN items i ON i.id = p.item_id
            JOIN gms_readable_libraries(actor) l ON l.id = i.library_id
            JOIN media_files f ON f.id = p.file_id
            LEFT JOIN user_item_data d ON d.user_id = actor AND d.item_id = p.item_id
            WHERE p.user_id = actor AND p.confirmation > coalesce(d.reset_confirmation, 0)
              AND (cardinality(requested) = 0 OR p.item_id = ANY(requested))
              AND gms_resume_container(f.relative_path) IS NOT NULL
            ORDER BY p.edition_id, p.confirmation DESC
        )
        SELECT p.item_id, p.edition_id, a.file_id, p.ticks, p.confirmation
        FROM latest p
        -- Only a current replacement on the same cut can stand in for
        -- a retired source. Keep all original playback reports intact.
        JOIN edition_files old ON old.edition_id=p.edition_id AND old.file_id=p.file_id
        LEFT JOIN managed_sources replacement
            ON old.retired AND replacement.item_id=p.item_id AND replacement.edition_id=p.edition_id
        JOIN gms_active_files a ON a.edition_id = p.edition_id
            AND a.file_id = coalesce(replacement.file_id, p.file_id)
        JOIN media_files f ON f.id = a.file_id
        WHERE f.available AND NOT f.needs_review AND gms_resume_container(f.relative_path) IS NOT NULL;
    END;
