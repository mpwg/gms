-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Match Direct Play's ASCII extensions, including its exclusion of a bare
-- dotfile such as "season/.mp4". Unknown formats have no resume container.
CREATE FUNCTION gms_resume_container(relative_path text)
    RETURNS text LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
    RETURN CASE WHEN length(split_part(relative_path, '/', -1)) > 4 THEN
        CASE lower(right(relative_path, 4) COLLATE "C")
            WHEN '.mkv' THEN 'mkv'
            WHEN '.mp4' THEN 'mov,mp4,m4a,3gp,3g2,mj2'
        END
    END;

-- Ignore unsupported files before ranking. Check availability afterwards
-- so a missing or unverified file never revives a superseded position.
CREATE OR REPLACE FUNCTION gms_current_positions(actor uuid, requested uuid[])
    RETURNS TABLE(item_id uuid, edition_id uuid, file_id uuid, position_ticks bigint, confirmation bigint)
    LANGUAGE sql STABLE
    BEGIN ATOMIC
        WITH latest AS (
            SELECT DISTINCT ON (p.edition_id)
                   p.item_id, p.edition_id, p.file_id, p.confirmation,
                   CASE WHEN p.reset_resume THEN 0 ELSE p.position_ticks END AS ticks,
                   f.available, f.needs_review
            FROM playback_sessions p JOIN items i ON i.id = p.item_id
            JOIN gms_readable_libraries(actor) l ON l.id = i.library_id
            JOIN media_files f ON f.id = p.file_id
            LEFT JOIN user_item_data d ON d.user_id = actor AND d.item_id = p.item_id
            WHERE p.user_id = actor AND p.confirmation > coalesce(d.reset_confirmation, 0)
              AND (cardinality(requested) = 0 OR p.item_id = ANY(requested))
              AND gms_resume_container(f.relative_path) IS NOT NULL
            ORDER BY p.edition_id, p.confirmation DESC
        )
        SELECT p.item_id, p.edition_id, p.file_id, p.ticks, p.confirmation
        FROM latest p WHERE p.available AND NOT p.needs_review;
    END;
