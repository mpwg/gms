-- SPDX-License-Identifier: AGPL-3.0-or-later

-- A previous Plex match is evidence. It is not a playable source.
CREATE TABLE plex_file_hints (
    library_id uuid NOT NULL,
    file_id uuid NOT NULL,
    item_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('movie','episode')),
    PRIMARY KEY (file_id,item_id),
    FOREIGN KEY (library_id,file_id) REFERENCES media_files(library_id,id) ON DELETE CASCADE,
    FOREIGN KEY (library_id,item_id,kind) REFERENCES items(library_id,id,kind) ON DELETE CASCADE
);

-- Retain the previous target even while its link is paused for review.
CREATE TABLE unmanaged_assignments (
    file_id uuid PRIMARY KEY,
    edition_id uuid NOT NULL,
    confirmed boolean NOT NULL,
    FOREIGN KEY (edition_id,file_id) REFERENCES edition_files ON DELETE CASCADE
);

-- A manager may withdraw an item even if its file still exists. Do not
-- automatically rediscover those bytes from their old name or NFO.
CREATE TABLE managed_file_history (
    file_id uuid PRIMARY KEY REFERENCES media_files ON DELETE CASCADE
);

INSERT INTO managed_file_history
    SELECT file_id FROM managed_sources
    UNION
    SELECT f.file_id FROM edition_files f JOIN editions e ON e.id=f.edition_id
    JOIN external_ids x ON x.item_id=e.item_id AND x.source IN ('radarr','sonarr')
    WHERE f.retired AND e.name='Source ' || replace(f.file_id::text,'-','')
    UNION
    SELECT file_id FROM confirmed_cuts;

-- Reusing the exact same item and cut may keep its existing link. Keep
-- playback history attached to the original item on every reassignment.
CREATE FUNCTION gms_claim_managed_file() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO managed_file_history VALUES (NEW.file_id) ON CONFLICT DO NOTHING;
    WITH previous AS (
        DELETE FROM unmanaged_assignments WHERE file_id=NEW.file_id RETURNING edition_id
    )
    UPDATE edition_files f SET retired=true FROM previous p
      WHERE f.file_id=NEW.file_id AND f.edition_id=p.edition_id
        AND f.edition_id<>NEW.edition_id AND NOT f.retired;
    RETURN NEW;
END;
$$;

CREATE TRIGGER claim_managed_file AFTER INSERT OR UPDATE OF file_id ON managed_sources
    FOR EACH ROW EXECUTE FUNCTION gms_claim_managed_file();
