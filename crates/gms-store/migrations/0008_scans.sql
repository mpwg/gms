-- SPDX-License-Identifier: AGPL-3.0-or-later

ALTER TABLE media_roots
    ADD COLUMN scan_generation bigint NOT NULL DEFAULT 0,
    ADD COLUMN fs_device bigint,
    ADD COLUMN fs_inode bigint;

ALTER TABLE media_files
    ADD COLUMN needs_review boolean NOT NULL DEFAULT true,
    ADD COLUMN fs_device bigint,
    ADD COLUMN fs_inode bigint,
    ADD COLUMN byte_length bigint CHECK (byte_length >= 0),
    ADD COLUMN modified_ns bigint,
    ADD COLUMN duration_ns bigint CHECK (duration_ns >= 0);

UPDATE media_files f SET needs_review = false
WHERE EXISTS (SELECT FROM edition_files ef WHERE ef.file_id = f.id);

-- Explicitly assigning a source to a cut resolves its pending identification.
CREATE FUNCTION gms_confirm_file() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE media_files SET needs_review = false WHERE id = NEW.file_id;
    RETURN NEW;
END;
$$;

CREATE TRIGGER confirm_file AFTER INSERT ON edition_files
    FOR EACH ROW EXECUTE FUNCTION gms_confirm_file();
