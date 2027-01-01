-- SPDX-License-Identifier: AGPL-3.0-or-later

ALTER TABLE sessions ADD UNIQUE (user_id, id);
ALTER TABLE editions ADD UNIQUE (item_id, id);

-- Order confirmations independently of the position, the wall clock and pings.
CREATE SEQUENCE playback_confirmation;

CREATE TABLE playback_sessions (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    session_id uuid,
    item_id uuid NOT NULL REFERENCES items ON DELETE CASCADE,
    edition_id uuid,
    file_id uuid,
    state text NOT NULL DEFAULT 'reserved'
        CHECK (state IN ('reserved', 'active', 'stopped', 'superseded')),
    last_seen_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    position_ticks bigint CHECK (position_ticks >= 0),
    confirmation bigint,
    CHECK ((state = 'reserved') = (edition_id IS NULL)),
    CHECK ((edition_id IS NULL) = (file_id IS NULL)),
    CHECK (state <> 'reserved' OR position_ticks IS NULL),
    CHECK ((position_ticks IS NULL) = (confirmation IS NULL)),
    -- Retiring a login prevents further writes but preserves the user's history.
    FOREIGN KEY (user_id, session_id) REFERENCES sessions(user_id, id)
        ON DELETE SET NULL (session_id),
    FOREIGN KEY (item_id, edition_id) REFERENCES editions(item_id, id) ON DELETE CASCADE,
    FOREIGN KEY (edition_id, file_id) REFERENCES edition_files ON DELETE CASCADE
);

CREATE UNIQUE INDEX playback_active ON playback_sessions(user_id, edition_id) WHERE state = 'active';
CREATE INDEX playback_resume ON playback_sessions(user_id, edition_id, confirmation DESC)
    WHERE confirmation IS NOT NULL;
