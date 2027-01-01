-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Catalog listings and filter choices resolve the same manager evidence.
-- Callers restrict the candidate items to the viewer's accessible catalog.
CREATE FUNCTION gms_item_categories(p_item_id uuid, p_library_id uuid, p_kind text)
    RETURNS TABLE(sort_title text, year integer, genres text[])
    LANGUAGE sql STABLE ROWS 1
    BEGIN ATOMIC
        SELECT CASE WHEN min(t.sort_title)=max(t.sort_title) THEN min(t.sort_title) END,
               CASE WHEN min(t.year)=max(t.year) THEN min(t.year) END,
               CASE WHEN min(t.genres)=max(t.genres) THEN min(t.genres) END
        FROM managed_titles t
        WHERE t.item_id=p_item_id AND t.library_id=p_library_id AND t.kind=p_kind
          AND coalesce((
              SELECT bool_or(x.instance=replace(t.instance_id::text,'-',''))
              FROM external_ids x
              WHERE x.item_id=t.item_id
                AND x.source=CASE t.kind WHEN 'movie' THEN 'radarr' ELSE 'sonarr' END
          ),true);
    END;

-- The same sort field is returned in lists and recent imports.
CREATE FUNCTION gms_item_sort_name(p_kind text, p_index integer, p_season integer,
                                   p_name text, p_sort_title text)
    RETURNS text LANGUAGE sql IMMUTABLE PARALLEL SAFE
    BEGIN ATOMIC
        SELECT CASE p_kind
            WHEN 'season' THEN lpad(p_index::text,greatest(4,length(p_index::text)),'0')
            WHEN 'episode' THEN
                lpad(p_season::text,greatest(3,length(p_season::text)),'0')
                || ' - ' || lpad(p_index::text,greatest(4,length(p_index::text)),'0')
                || ' - ' || p_name
            ELSE gms_sort_name(coalesce(p_sort_title,p_name))
        END;
    END;
