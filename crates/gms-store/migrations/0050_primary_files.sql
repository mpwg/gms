-- SPDX-License-Identifier: AGPL-3.0-or-later

-- An edition may consist of several consecutive files. Secondary files
-- cannot make the movie available or represent its opening timeline.
CREATE VIEW gms_primary_files AS
    SELECT a.library_id,a.edition_id,a.file_id
    FROM gms_active_files a
    WHERE NOT EXISTS (SELECT FROM gms_additional_parts p WHERE p.file_id=a.file_id);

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
            JOIN gms_primary_files ef ON ef.edition_id = e.id
            JOIN media_files f ON f.id = ef.file_id AND f.available AND NOT f.needs_review
        );
    END;

CREATE OR REPLACE FUNCTION gms_video_summary(catalog_item uuid, catalog_library uuid)
    RETURNS TABLE(video_container text, runtime_ticks bigint)
    LANGUAGE sql STABLE STRICT
    BEGIN ATOMIC
        SELECT gms_resume_container(f.relative_path), f.duration_ns / 100
        FROM editions e
        JOIN gms_primary_files a ON a.edition_id=e.id
        JOIN media_files f ON f.id=a.file_id
        WHERE e.item_id=catalog_item AND e.library_id=catalog_library
          AND f.available AND NOT f.needs_review AND f.fs_device IS NOT NULL
          AND gms_resume_container(f.relative_path) IS NOT NULL
        ORDER BY e.name,e.id,f.id LIMIT 1;
    END;

CREATE OR REPLACE VIEW gms_segment_sources AS
    SELECT e.item_id, e.name, a.edition_id, a.file_id, f.duration_ns / 100 AS runtime_ticks
    FROM media_files f
    JOIN gms_primary_files a ON a.file_id=f.id
    JOIN editions e ON e.id=a.edition_id
    WHERE f.available AND NOT f.needs_review AND f.fs_device IS NOT NULL
      AND gms_resume_container(f.relative_path) IS NOT NULL;
