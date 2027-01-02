-- SPDX-License-Identifier: AGPL-3.0-or-later

-- A player can supply the same external ID as the administration browser.
-- Keep replacement, display names and revocation independent in each channel.
ALTER TABLE devices
    ADD COLUMN admin_browser boolean NOT NULL DEFAULT false,
    DROP CONSTRAINT devices_user_id_external_id_key,
    ADD UNIQUE (user_id, external_id, admin_browser);

-- Reuse browser-only rows. For a shared row retain the API device and
-- move the existing browser logins without changing any session IDs.
UPDATE devices d SET admin_browser=true, name='GMS Administration'
WHERE EXISTS (SELECT FROM sessions s WHERE s.device_id=d.id AND s.admin_browser)
  AND NOT EXISTS (SELECT FROM sessions s WHERE s.device_id=d.id AND NOT s.admin_browser);

WITH separated AS (
    INSERT INTO devices(user_id, external_id, name, admin_browser)
    SELECT d.user_id, d.external_id, 'GMS Administration', true
    FROM devices d
    WHERE NOT d.admin_browser
      AND EXISTS (SELECT FROM sessions s WHERE s.device_id=d.id AND s.admin_browser)
    RETURNING id, user_id, external_id
)
UPDATE sessions s SET device_id=b.id
FROM separated b JOIN devices d USING (user_id, external_id)
WHERE s.admin_browser AND s.device_id=d.id AND NOT d.admin_browser;

ALTER TABLE sessions DROP CONSTRAINT sessions_user_id_device_id_fkey;
ALTER TABLE devices
    DROP CONSTRAINT devices_user_id_id_key,
    ADD UNIQUE (user_id, id, admin_browser);
ALTER TABLE sessions
    ADD FOREIGN KEY (user_id, device_id, admin_browser)
        REFERENCES devices(user_id, id, admin_browser) ON DELETE CASCADE;

-- The client identifies a login. The administrator's label survives logout.
ALTER TABLE sessions
    ADD COLUMN app_name text NOT NULL DEFAULT '' CHECK (char_length(app_name) <= 256),
    ADD COLUMN app_version text NOT NULL DEFAULT '' CHECK (char_length(app_version) <= 256);

CREATE TABLE device_options (
    id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    external_id text NOT NULL UNIQUE CHECK (btrim(external_id) <> ''),
    custom_name text CHECK (
        char_length(custom_name) BETWEEN 1 AND 256 AND btrim(custom_name) <> ''
        AND custom_name !~ '[[:cntrl:]]'
    )
);
