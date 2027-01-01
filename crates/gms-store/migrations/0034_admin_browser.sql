-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Existing sessions were issued for the API, including Quick Connect.
ALTER TABLE sessions ADD COLUMN admin_browser boolean NOT NULL DEFAULT false;
