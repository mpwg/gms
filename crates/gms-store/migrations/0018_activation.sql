-- SPDX-License-Identifier: AGPL-3.0-or-later

-- A reissue replaces the one outstanding grant for this account.
CREATE TABLE activation_tokens (
    user_id uuid PRIMARY KEY REFERENCES users ON DELETE CASCADE,
    token_digest bytea NOT NULL UNIQUE CHECK (octet_length(token_digest) = 32),
    expires_at timestamptz NOT NULL CHECK (isfinite(expires_at))
);

-- Re-enabling an account must not revive an earlier activation link.
CREATE FUNCTION gms_revoke_activation() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM activation_tokens WHERE user_id = NEW.id;
    RETURN NEW;
END;
$$;

CREATE TRIGGER revoke_activation AFTER UPDATE OF enabled ON users
    FOR EACH ROW WHEN (OLD.enabled AND NOT NEW.enabled)
    EXECUTE FUNCTION gms_revoke_activation();
