-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Playback position, state and authorization stay relational. The player
-- reports these additional flags together on start or progress.
ALTER TABLE playback_sessions ADD COLUMN reported_state jsonb NOT NULL DEFAULT '{}'
    CHECK (jsonb_typeof(reported_state)='object' AND octet_length(reported_state::text)<=256);
