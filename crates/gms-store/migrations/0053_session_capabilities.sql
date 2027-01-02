-- SPDX-License-Identifier: AGPL-3.0-or-later

-- A capability report replaces the previous document for one API login.
CREATE TABLE session_capabilities (
    session_id uuid PRIMARY KEY REFERENCES sessions ON DELETE CASCADE,
    reported_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    payload jsonb NOT NULL CHECK (
        jsonb_typeof(payload) = 'object'
        AND octet_length(payload::text) <= 65536
    )
);

CREATE INDEX playback_session_last_seen ON playback_sessions(session_id, last_seen_at DESC)
    WHERE session_id IS NOT NULL;
