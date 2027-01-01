-- SPDX-License-Identifier: AGPL-3.0-or-later

ALTER TABLE tracks
    ADD COLUMN channels bigint CHECK (channels BETWEEN 1 AND 4294967295),
    ADD COLUMN sample_rate bigint CHECK (sample_rate BETWEEN 1 AND 4294967295),
    ADD CONSTRAINT audio_details_only CHECK (
        kind = 'audio' OR (channels IS NULL AND sample_rate IS NULL)
    );
