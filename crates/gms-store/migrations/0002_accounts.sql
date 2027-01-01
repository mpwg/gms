-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Use the same normalisation in lookups and in the unique constraint.
CREATE FUNCTION gms_login_key(text) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
    RETURN normalize(casefold(btrim(normalize($1, NFKC)) COLLATE "pg_unicode_fast"), NFC);

CREATE TABLE users (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    username text NOT NULL CHECK (char_length(username) BETWEEN 1 AND 128),
    login_key text GENERATED ALWAYS AS (gms_login_key(username)) STORED UNIQUE,
    role text NOT NULL DEFAULT 'user' CHECK (role IN ('admin', 'user')),
    enabled boolean NOT NULL DEFAULT false,
    CHECK (login_key <> '')
);

CREATE TABLE credentials (
    user_id uuid PRIMARY KEY REFERENCES users ON DELETE CASCADE,
    password_hash text NOT NULL CHECK (password_hash <> '')
);

CREATE TABLE libraries (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    name text NOT NULL CHECK (btrim(name) <> ''),
    kind text NOT NULL CHECK (kind IN ('movies', 'shows'))
);

CREATE TABLE library_grants (
    user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    library_id uuid NOT NULL REFERENCES libraries ON DELETE CASCADE,
    PRIMARY KEY (user_id, library_id)
);
