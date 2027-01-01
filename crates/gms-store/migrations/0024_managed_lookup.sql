-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Only the manager knows the title directory, year and provider ID.
-- Existing registrations acquire these values on the next import.
CREATE TABLE managed_titles (
    library_id uuid NOT NULL,
    instance_id uuid NOT NULL,
    item_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('movie', 'series')),
    path text NOT NULL CHECK (
        path LIKE '/%' AND path !~ '(^|/)[.]{1,2}(/|$)|//|/$|\\|[[:cntrl:]]'
    ),
    year integer CHECK (year BETWEEN 1 AND 9999),
    provider integer CHECK (provider > 0),
    PRIMARY KEY (instance_id, item_id),
    FOREIGN KEY (library_id, instance_id) REFERENCES managed_instances(library_id, id) ON DELETE CASCADE,
    FOREIGN KEY (library_id, item_id, kind) REFERENCES items(library_id, id, kind) ON DELETE CASCADE
);
