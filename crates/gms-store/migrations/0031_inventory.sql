-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Preserve the first import of each file across rescans and renames.
-- Older files have no recorded import time and share the migration time.
ALTER TABLE media_files
    ADD COLUMN imported_at timestamptz NOT NULL DEFAULT statement_timestamp();

-- A page can include managed titles from multiple instances.
CREATE INDEX managed_titles_by_item ON managed_titles(item_id);
