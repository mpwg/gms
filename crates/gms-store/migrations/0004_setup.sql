-- SPDX-License-Identifier: AGPL-3.0-or-later

ALTER TABLE server_identity ADD COLUMN configured boolean NOT NULL DEFAULT false;

UPDATE server_identity SET configured = EXISTS (SELECT FROM users WHERE role = 'admin');
