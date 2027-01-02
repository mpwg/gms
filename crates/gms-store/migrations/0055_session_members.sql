-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Additional viewers belong to an API login, never to its replacement.
CREATE TABLE session_members (
    session_id uuid NOT NULL REFERENCES sessions ON DELETE CASCADE,
    user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    PRIMARY KEY (session_id, user_id)
);
