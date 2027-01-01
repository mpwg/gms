-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Leave earlier images untouched. Readers inspect their original bytes on demand.
ALTER TABLE item_artwork
    ADD COLUMN width integer CHECK (width BETWEEN 1 AND 8192),
    ADD COLUMN height integer CHECK (height BETWEEN 1 AND 8192),
    ADD CHECK ((width IS NULL) = (height IS NULL));
