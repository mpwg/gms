-- SPDX-License-Identifier: AGPL-3.0-or-later

ALTER TABLE users
    ADD COLUMN sync_play_access text NOT NULL DEFAULT 'CreateAndJoinGroups'
        CHECK (sync_play_access IN ('CreateAndJoinGroups', 'JoinGroups', 'None'));
