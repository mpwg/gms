-- SPDX-License-Identifier: AGPL-3.0-or-later

-- NULL disables the periodic refresh. Manual refreshes remain independent.
ALTER TABLE server_identity
    ADD COLUMN allow_video_transcoding boolean NOT NULL DEFAULT false,
    ADD COLUMN refresh_minutes integer DEFAULT 15 CHECK (refresh_minutes BETWEEN 1 AND 1440);
