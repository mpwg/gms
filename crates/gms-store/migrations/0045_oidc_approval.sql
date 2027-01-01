-- SPDX-License-Identifier: AGPL-3.0-or-later

-- A new link for the same claims must never inherit an earlier approval.
ALTER TABLE oidc_identities ADD COLUMN id uuid NOT NULL UNIQUE DEFAULT gen_random_uuid();

ALTER TABLE quick_connect
    ADD COLUMN approved_oidc_id uuid REFERENCES oidc_identities(id) ON DELETE CASCADE,
    ADD CHECK (approved_session_id IS NULL OR approved_oidc_id IS NULL);

-- Re-enabling the account keeps its links but cannot revive an approval.
CREATE FUNCTION gms_revoke_oidc_approvals() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM quick_connect q USING oidc_identities i
        WHERE q.approved_oidc_id = i.id AND i.user_id = NEW.id;
    RETURN NEW;
END;
$$;

CREATE TRIGGER revoke_oidc_approvals AFTER UPDATE OF enabled ON users
    FOR EACH ROW WHEN (OLD.enabled AND NOT NEW.enabled)
    EXECUTE FUNCTION gms_revoke_oidc_approvals();
