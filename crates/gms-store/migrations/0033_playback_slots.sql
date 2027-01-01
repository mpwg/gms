-- SPDX-License-Identifier: AGPL-3.0-or-later

ALTER TABLE users
    ADD COLUMN max_streams integer CHECK (max_streams > 0),
    ADD COLUMN remote_bitrate bigint CHECK (remote_bitrate > 0);

-- A superseded progress writer may still be streaming. Conversely, Direct
-- Play can start before its first report, even without a PlaySessionId.
CREATE TABLE playback_slots (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    generation uuid NOT NULL DEFAULT gen_random_uuid(),
    user_id uuid NOT NULL,
    session_id uuid NOT NULL,
    item_id uuid NOT NULL,
    edition_id uuid NOT NULL,
    file_id uuid NOT NULL,
    play_session_id uuid UNIQUE REFERENCES playback_sessions(id) ON DELETE CASCADE,
    -- Keep closed IDs terminal while their login exists. Anonymous entries
    -- have no reusable client ID and can be discarded after closing.
    expires_at timestamptz DEFAULT (clock_timestamp() + interval '90 seconds'),
    FOREIGN KEY (user_id, session_id) REFERENCES sessions(user_id, id) ON DELETE CASCADE,
    FOREIGN KEY (item_id, edition_id) REFERENCES editions(item_id, id) ON DELETE CASCADE,
    FOREIGN KEY (edition_id, file_id) REFERENCES edition_files ON DELETE CASCADE
);

CREATE INDEX playback_slots_account ON playback_slots(user_id, expires_at)
    WHERE expires_at IS NOT NULL;
CREATE UNIQUE INDEX playback_slots_anonymous ON playback_slots(session_id, item_id, file_id)
    WHERE play_session_id IS NULL AND expires_at IS NOT NULL;

-- Carry live reports across the upgrade without granting an extra timeout.
INSERT INTO playback_slots(user_id, session_id, item_id, edition_id, file_id, play_session_id, expires_at)
SELECT p.user_id, p.session_id, p.item_id, p.edition_id, p.file_id, p.id, p.last_seen_at + interval '90 seconds'
FROM playback_sessions p
JOIN sessions s ON s.id=p.session_id AND s.revoked_at IS NULL AND s.expires_at > now()
WHERE p.state='active' AND p.last_seen_at > now() - interval '90 seconds';
