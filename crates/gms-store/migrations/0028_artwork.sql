-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Preserve every existing local poster, its tag and its bytes on upgrade.
-- A manual selection occupies a separate row from each provider's image.
CREATE TABLE artwork_policies (
    library_id uuid PRIMARY KEY REFERENCES libraries ON DELETE CASCADE,
    providers text[] NOT NULL CHECK (
        cardinality(providers) BETWEEN 1 AND 3
        AND providers <@ ARRAY['tmdb','tvdb','fanart'] AND array_position(providers,NULL) IS NULL
    )
);

DROP FUNCTION gms_catalog_entries(uuid);
ALTER TABLE item_posters RENAME TO item_artwork;
ALTER TABLE item_artwork
    DROP CONSTRAINT item_posters_pkey,
    ADD COLUMN kind text NOT NULL DEFAULT 'primary' CHECK (kind IN ('primary','backdrop')),
    ADD COLUMN source text NOT NULL DEFAULT 'manual' CHECK (source IN ('manual','tmdb','tvdb','fanart')),
    ADD COLUMN asset text,
    ADD COLUMN updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    ADD CHECK ((source='manual')=(asset IS NULL) AND octet_length(asset) BETWEEN 1 AND 512),
    ADD PRIMARY KEY (item_id,kind,source);

-- Keep the hot catalog path free of image bytes. Select a single source
-- for each kind before joining to the item or retrieving a full body.
CREATE VIEW gms_selected_artwork AS
    SELECT DISTINCT ON (a.item_id,a.kind) a.item_id, a.kind, a.source, a.tag
    FROM item_artwork a JOIN items i ON i.id=a.item_id
    LEFT JOIN artwork_policies p ON p.library_id=i.library_id
    WHERE a.source='manual' OR a.source=ANY(coalesce(p.providers,ARRAY['tmdb','tvdb','fanart']))
    ORDER BY a.item_id,a.kind,(a.source='manual') DESC,
        array_position(coalesce(p.providers,ARRAY['tmdb','tvdb','fanart']),a.source);

CREATE FUNCTION gms_catalog_entries(actor uuid)
    RETURNS TABLE (
        id uuid, library_id uuid, name text, kind text, parent_id uuid, index_number integer,
        series_id uuid, series_name text, season_id uuid, season_name text,
        parent_index_number integer, primary_tag uuid, premiere_at timestamptz, premiere_date text,
        overview text, original_title text, tagline text, backdrop_tag uuid
    )
    LANGUAGE sql STABLE
    BEGIN ATOMIC
        WITH translated AS (
            SELECT v.item_id,
                   max(v.value) FILTER (WHERE v.field='title') AS title,
                   max(v.value) FILTER (WHERE v.field='overview') AS overview,
                   max(v.value) FILTER (WHERE v.field='original_title') AS original_title,
                   max(v.value) FILTER (WHERE v.field='tagline') AS tagline
            FROM gms_text_fields(actor,NULL) v GROUP BY v.item_id
        )
        SELECT i.id, i.library_id, coalesce(t.title,i.name), i.kind, i.parent_id, i.index_number,
               series.id, coalesce(show_text.title,series.name),
               season.id, coalesce(season_text.title,season.name), season.index_number,
               poster.tag, premiere.premiere_at,
               to_char(premiere.premiere_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS"Z"'),
               t.overview, t.original_title, t.tagline, backdrop.tag
        FROM gms_available_items(actor) i
        LEFT JOIN premieres premiere ON premiere.item_id=i.id
        LEFT JOIN gms_selected_artwork poster ON poster.item_id=i.id AND poster.kind='primary'
        LEFT JOIN gms_selected_artwork backdrop ON backdrop.item_id=i.id AND backdrop.kind='backdrop'
        LEFT JOIN items season ON i.kind='episode' AND season.id=i.parent_id
        LEFT JOIN items series ON series.id=CASE i.kind
            WHEN 'season' THEN i.parent_id WHEN 'episode' THEN season.parent_id END
        LEFT JOIN translated t ON t.item_id=i.id
        LEFT JOIN translated show_text ON show_text.item_id=series.id
        LEFT JOIN translated season_text ON season_text.item_id=season.id;
    END;
