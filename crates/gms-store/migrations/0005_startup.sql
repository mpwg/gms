-- SPDX-License-Identifier: AGPL-3.0-or-later

ALTER TABLE server_identity
    ADD COLUMN wizard_finished boolean NOT NULL DEFAULT false,
    ADD COLUMN server_name text NOT NULL DEFAULT 'Géhri Media Server',
    ADD COLUMN ui_culture text NOT NULL DEFAULT 'en-US',
    ADD COLUMN metadata_country text NOT NULL DEFAULT 'US',
    ADD COLUMN metadata_language text NOT NULL DEFAULT 'en',
    ADD COLUMN remote_access boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT wizard_requires_owner CHECK (NOT wizard_finished OR configured);

UPDATE server_identity SET wizard_finished = configured;
