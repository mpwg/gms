-- SPDX-License-Identifier: AGPL-3.0-or-later

CREATE TABLE user_configuration (
    user_id uuid PRIMARY KEY REFERENCES users ON DELETE CASCADE,
    settings jsonb NOT NULL CHECK (
        jsonb_typeof(settings) = 'object'
        AND octet_length(settings::text) <= 65536
    )
);
