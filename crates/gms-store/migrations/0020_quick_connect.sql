-- SPDX-License-Identifier: AGPL-3.0-or-later

CREATE TABLE quick_connect (
    secret_digest bytea PRIMARY KEY CHECK (octet_length(secret_digest) = 32),
    code text NOT NULL UNIQUE CHECK (code ~ '^[0-9]{6}$'),
    device_id text NOT NULL CHECK (char_length(device_id) BETWEEN 1 AND 256),
    device_name text NOT NULL CHECK (char_length(device_name) BETWEEN 1 AND 256),
    app_name text NOT NULL CHECK (char_length(app_name) BETWEEN 1 AND 256),
    app_version text NOT NULL CHECK (char_length(app_version) BETWEEN 1 AND 256),
    date_added timestamptz NOT NULL DEFAULT statement_timestamp(),
    expires_at timestamptz NOT NULL DEFAULT (statement_timestamp() + interval '5 minutes'),
    approved_session_id uuid REFERENCES sessions ON DELETE CASCADE
);

-- Share the confirmation budget across every session of the same account.
CREATE TABLE quick_connect_failures (
    user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    failed_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

CREATE INDEX quick_connect_failures_by_user ON quick_connect_failures(user_id, failed_at);
