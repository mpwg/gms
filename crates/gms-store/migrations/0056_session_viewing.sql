-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Display requests are commands. Only an explicit viewing report sets this state.
CREATE TABLE session_viewing (
    session_id uuid PRIMARY KEY REFERENCES sessions ON DELETE CASCADE,
    item_id uuid NOT NULL REFERENCES items ON DELETE CASCADE,
    reported_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

CREATE INDEX session_viewing_by_item ON session_viewing(item_id);
