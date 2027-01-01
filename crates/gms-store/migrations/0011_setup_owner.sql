-- SPDX-License-Identifier: AGPL-3.0-or-later

ALTER TABLE server_identity ADD COLUMN setup_owner uuid REFERENCES users ON DELETE SET NULL;

-- A legacy installation with several administrators has no reliable owner history.
UPDATE server_identity
SET setup_owner = candidate.id
FROM (
    SELECT id, count(*) OVER () AS admins FROM users WHERE role = 'admin'
) candidate
WHERE configured AND candidate.admins = 1;
