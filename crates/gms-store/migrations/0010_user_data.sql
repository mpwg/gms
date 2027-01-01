-- SPDX-License-Identifier: AGPL-3.0-or-later

CREATE TABLE user_item_data (
    user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    item_id uuid NOT NULL REFERENCES items ON DELETE CASCADE,
    is_favorite boolean NOT NULL DEFAULT false,
    play_count integer NOT NULL DEFAULT 0 CHECK (play_count >= 0),
    reset_confirmation bigint,
    PRIMARY KEY (user_id, item_id)
);

-- Use the same visible catalog for lists, direct reads and personal updates.
-- An available episode also makes its season and series visible.
CREATE FUNCTION gms_available_items(actor uuid)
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
            JOIN edition_files ef ON ef.edition_id = e.id
            JOIN media_files f ON f.id = ef.file_id AND f.available AND NOT f.needs_review
        );
    END;

-- Keep the physical stop position in playback history even when it should
-- no longer be offered as a resume point.
ALTER TABLE playback_sessions ADD COLUMN reset_resume boolean NOT NULL DEFAULT false;

CREATE FUNCTION gms_current_positions(actor uuid, requested uuid[])
    RETURNS TABLE(item_id uuid, edition_id uuid, file_id uuid, position_ticks bigint, confirmation bigint)
    LANGUAGE sql STABLE
    BEGIN ATOMIC
        WITH latest AS (
            SELECT DISTINCT ON (p.edition_id)
                   p.item_id, p.edition_id, p.file_id, p.confirmation,
                   CASE WHEN p.reset_resume THEN 0 ELSE p.position_ticks END AS ticks
            FROM playback_sessions p JOIN items i ON i.id = p.item_id
            JOIN gms_readable_libraries(actor) l ON l.id = i.library_id
            LEFT JOIN user_item_data d ON d.user_id = actor AND d.item_id = p.item_id
            WHERE p.user_id = actor AND p.confirmation > coalesce(d.reset_confirmation, 0)
              AND (cardinality(requested) = 0 OR p.item_id = ANY(requested))
            ORDER BY p.edition_id, p.confirmation DESC
        )
        SELECT p.item_id, p.edition_id, p.file_id, p.ticks, p.confirmation
        FROM latest p JOIN media_files f ON f.id = p.file_id
        WHERE f.available AND NOT f.needs_review;
    END;
