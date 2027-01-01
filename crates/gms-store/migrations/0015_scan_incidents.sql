-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Keep the last completed scan that excluded entries, even after a clean
-- retry. Never log the absolute file location or the target of a link.
CREATE TABLE scan_incidents (
    root_id uuid PRIMARY KEY REFERENCES media_roots ON DELETE CASCADE,
    generation bigint NOT NULL CHECK (generation > 0),
    rejected_containers bigint NOT NULL CHECK (rejected_containers >= 0),
    symbolic_links bigint NOT NULL CHECK (symbolic_links >= 0),
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    CHECK (rejected_containers > 0 OR symbolic_links > 0)
);
