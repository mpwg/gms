-- SPDX-License-Identifier: AGPL-3.0-or-later

ALTER TABLE users
    ADD COLUMN enable_content_downloading boolean NOT NULL DEFAULT true,
    ADD COLUMN enable_video_playback_transcoding boolean NOT NULL DEFAULT false;

-- File transfers count toward the same account limit. They must not
-- take over a player's lease or accept playback reports from a client.
ALTER TABLE playback_slots
    ADD COLUMN downloading boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT downloads_have_no_progress CHECK (NOT downloading OR play_session_id IS NULL);

DROP INDEX playback_slots_anonymous;
CREATE UNIQUE INDEX playback_slots_anonymous ON playback_slots(session_id, item_id, file_id, downloading)
    WHERE play_session_id IS NULL AND expires_at IS NOT NULL;
