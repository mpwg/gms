-- SPDX-License-Identifier: AGPL-3.0-or-later

ALTER TABLE item_posters ADD COLUMN tag uuid NOT NULL DEFAULT gen_random_uuid();

CREATE TABLE premieres (
    item_id uuid PRIMARY KEY REFERENCES items ON DELETE CASCADE,
    premiere_at timestamptz NOT NULL CHECK (isfinite(premiere_at))
);

CREATE INDEX premieres_by_date ON premieres(premiere_at, item_id);

-- Catalog pages and Next Up share the same visible rows and field names.
-- Avoid fetching poster bytes when only the current cache tag is needed.
CREATE FUNCTION gms_catalog_entries(actor uuid)
    RETURNS TABLE (
        id uuid, library_id uuid, name text, kind text, parent_id uuid, index_number integer,
        series_id uuid, series_name text, season_id uuid, season_name text,
        parent_index_number integer, primary_tag uuid, premiere_at timestamptz, premiere_date text
    )
    LANGUAGE sql STABLE
    BEGIN ATOMIC
        SELECT i.id, i.library_id, i.name, i.kind, i.parent_id, i.index_number,
               series.id, series.name, season.id, season.name, season.index_number,
               poster.tag, premiere.premiere_at,
               to_char(premiere.premiere_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')
        FROM gms_available_items(actor) i
        LEFT JOIN premieres premiere ON premiere.item_id=i.id
        LEFT JOIN item_posters poster ON poster.item_id=i.id
        LEFT JOIN items season ON i.kind = 'episode' AND season.id = i.parent_id
        LEFT JOIN items series ON series.id = CASE i.kind
            WHEN 'season' THEN i.parent_id WHEN 'episode' THEN season.parent_id END;
    END;
