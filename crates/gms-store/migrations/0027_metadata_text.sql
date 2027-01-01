-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Preferences affect the presentation of a stable item, never its identity.
CREATE TABLE metadata_policies (
    library_id uuid PRIMARY KEY REFERENCES libraries ON DELETE CASCADE,
    default_language text NOT NULL CHECK (char_length(default_language) BETWEEN 2 AND 16),
    fallbacks text[] NOT NULL CHECK (cardinality(fallbacks)<=16 AND array_position(fallbacks,NULL) IS NULL),
    providers text[] NOT NULL CHECK (
        cardinality(providers) BETWEEN 1 AND 2
        AND providers <@ ARRAY['tmdb','tvdb'] AND array_position(providers,NULL) IS NULL
    )
);

CREATE TABLE metadata_preferences (
    user_id uuid PRIMARY KEY REFERENCES users ON DELETE CASCADE,
    language text NOT NULL CHECK (char_length(language) BETWEEN 2 AND 16)
);

-- Keep corrections in a distinct row so the latest provider value is
-- immediately available if an editor releases a single field.
CREATE TABLE metadata_values (
    item_id uuid NOT NULL REFERENCES items ON DELETE CASCADE,
    language text NOT NULL CHECK (char_length(language) BETWEEN 2 AND 16),
    field text NOT NULL CHECK (field IN ('title','original_title','overview','tagline')),
    source text NOT NULL CHECK (source IN ('manual','tmdb','tvdb')),
    value text NOT NULL CHECK (octet_length(value) BETWEEN 1 AND 65536 AND btrim(value)<>''),
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (item_id,language,field,source)
);

-- Search all sources in the requested language before trying the next
-- language. Each field can select a different source or fallback.
CREATE FUNCTION gms_text_fields(actor uuid, requested uuid)
    RETURNS TABLE (
        item_id uuid, field text, language text, source text, value text,
        locked boolean, updated_at timestamptz
    )
    LANGUAGE sql STABLE
    BEGIN ATOMIC
        WITH preferences AS (
            SELECT l.id,
                   array_prepend(coalesce(p.language, m.default_language, lower(s.metadata_language)),
                                 coalesce(m.fallbacks,'{}'::text[])) AS languages,
                   coalesce(m.providers, ARRAY['tmdb','tvdb']) AS providers
            FROM gms_readable_libraries(actor) l
            CROSS JOIN server_identity s
            LEFT JOIN metadata_policies m ON m.library_id=l.id
            LEFT JOIN metadata_preferences p ON p.user_id=actor
        )
        SELECT DISTINCT ON (v.item_id,v.field)
               v.item_id, v.field, v.language, v.source, v.value,
               v.source='manual', v.updated_at
        FROM metadata_values v
        JOIN items i ON i.id=v.item_id
        JOIN preferences p ON p.id=i.library_id
        WHERE (requested IS NULL OR v.item_id=requested)
          AND v.language=ANY(p.languages)
          AND (v.source='manual' OR v.source=ANY(p.providers))
        ORDER BY v.item_id, v.field, array_position(p.languages,v.language),
                 (v.source='manual') DESC, array_position(p.providers,v.source);
    END;

-- Search, sort, next episodes and resume all use the same presentation.
-- Resolve one row per item before joining a series or season name.
DROP FUNCTION gms_catalog_entries(uuid);
CREATE FUNCTION gms_catalog_entries(actor uuid)
    RETURNS TABLE (
        id uuid, library_id uuid, name text, kind text, parent_id uuid, index_number integer,
        series_id uuid, series_name text, season_id uuid, season_name text,
        parent_index_number integer, primary_tag uuid, premiere_at timestamptz, premiere_date text,
        overview text, original_title text, tagline text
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
               t.overview, t.original_title, t.tagline
        FROM gms_available_items(actor) i
        LEFT JOIN premieres premiere ON premiere.item_id=i.id
        LEFT JOIN item_posters poster ON poster.item_id=i.id
        LEFT JOIN items season ON i.kind='episode' AND season.id=i.parent_id
        LEFT JOIN items series ON series.id=CASE i.kind
            WHEN 'season' THEN i.parent_id WHEN 'episode' THEN season.parent_id END
        LEFT JOIN translated t ON t.item_id=i.id
        LEFT JOIN translated show_text ON show_text.item_id=series.id
        LEFT JOIN translated season_text ON season_text.item_id=season.id;
    END;
