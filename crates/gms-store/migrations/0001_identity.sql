-- SPDX-License-Identifier: AGPL-3.0-or-later

CREATE TABLE server_identity (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    id uuid NOT NULL UNIQUE DEFAULT gen_random_uuid()
);

INSERT INTO server_identity DEFAULT VALUES;
