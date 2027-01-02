-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Attach the default source only to already authorized catalog rows.
-- Use the same order as Direct Play without reading the filesystem.
CREATE FUNCTION gms_video_summary(catalog_item uuid, catalog_library uuid)
    RETURNS TABLE(video_container text, runtime_ticks bigint)
    LANGUAGE sql STABLE STRICT
    BEGIN ATOMIC
        SELECT gms_resume_container(f.relative_path), f.duration_ns / 100
        FROM editions e
        JOIN gms_active_files a ON a.edition_id=e.id
        JOIN media_files f ON f.id=a.file_id
        WHERE e.item_id=catalog_item AND e.library_id=catalog_library
          AND f.available AND NOT f.needs_review AND f.fs_device IS NOT NULL
          AND gms_resume_container(f.relative_path) IS NOT NULL
        ORDER BY e.name,e.id,f.id LIMIT 1;
    END;
