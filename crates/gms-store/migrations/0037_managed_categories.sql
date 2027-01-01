-- SPDX-License-Identifier: AGPL-3.0-or-later

-- The next successful service snapshot populates existing registrations.
ALTER TABLE managed_titles
    ADD COLUMN sort_title text CHECK (sort_title IS NULL OR btrim(sort_title) <> ''),
    ADD COLUMN genres text[] NOT NULL DEFAULT '{}' CHECK (array_position(genres, NULL) IS NULL);

-- Observed English sorting defaults in the isolated 12.4.0 catalog.
-- Use one key for the visible field and the ordering before LIMIT/OFFSET.
CREATE FUNCTION gms_sort_name(title text)
RETURNS text LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
BEGIN ATOMIC
    WITH folded AS (
        SELECT translate(
            regexp_replace(normalize(casefold(title COLLATE "pg_unicode_fast"), NFD),
                           U&'[\0300-\036f]', '', 'g'),
            '.+,-&''', '  ') AS value
    ), words AS (
        SELECT coalesce(string_agg(word, ' ' ORDER BY position), value) AS value
        FROM folded
        LEFT JOIN LATERAL string_to_table(value,' ') WITH ORDINALITY AS w(word,position)
          ON word NOT IN ('a','an','the')
        GROUP BY value
    )
    SELECT coalesce(string_agg(
        CASE WHEN part[1] ~ '^[0-9]' THEN lpad(part[1],greatest(length(part[1]),10),'0')
             ELSE part[1] END, '' ORDER BY position), '')
    FROM words, regexp_matches(value,'[0-9]+|[^0-9]+','g') WITH ORDINALITY AS p(part,position);
END;
