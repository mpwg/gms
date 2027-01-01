-- SPDX-License-Identifier: AGPL-3.0-or-later

-- A partial identity cannot establish that the current path still contains
-- the same file. Keep its catalog links, tracks and duration for review.
UPDATE media_files
SET available = false, needs_review = true,
    fs_device = NULL, fs_inode = NULL, byte_length = NULL, modified_ns = NULL
WHERE num_nonnulls(fs_device, fs_inode, byte_length, modified_ns) BETWEEN 1 AND 3;

-- A file registered before its first scan has no identity yet.
ALTER TABLE media_files ADD CONSTRAINT media_files_scan_identity
    CHECK (num_nonnulls(fs_device, fs_inode, byte_length, modified_ns) IN (0, 4));

-- A fresh scan must establish the root identity before its files return.
-- Retain complete file identities so the scan can recognize unchanged files.
WITH invalid_roots AS (
    UPDATE media_roots
    SET fs_device = NULL, fs_inode = NULL, scan_generation = scan_generation + 1
    WHERE num_nonnulls(fs_device, fs_inode) = 1
    RETURNING id
)
UPDATE media_files SET available = false
WHERE root_id IN (SELECT id FROM invalid_roots) AND available;

ALTER TABLE media_roots ADD CONSTRAINT media_roots_scan_identity
    CHECK (num_nonnulls(fs_device, fs_inode) IN (0, 2));
