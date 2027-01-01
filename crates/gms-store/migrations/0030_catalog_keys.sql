-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Application credentials start without access, including existing keys.
CREATE TABLE catalog_key_grants (
    key_id bigint NOT NULL REFERENCES api_keys ON DELETE CASCADE,
    library_id uuid NOT NULL REFERENCES libraries ON DELETE CASCADE,
    PRIMARY KEY (key_id, library_id)
);
