-- SPDX-License-Identifier: AGPL-3.0-or-later

CREATE TABLE playlists (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    owner_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    name text NOT NULL CHECK (btrim(name) <> ''),
    is_public boolean NOT NULL DEFAULT false
);

CREATE TABLE playlist_shares (
    playlist_id uuid NOT NULL REFERENCES playlists ON DELETE CASCADE,
    user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    can_edit boolean NOT NULL,
    PRIMARY KEY (playlist_id, user_id)
);

-- A media ID may occupy more than one position in a playlist.
CREATE TABLE playlist_items (
    playlist_id uuid NOT NULL REFERENCES playlists ON DELETE CASCADE,
    position bigint NOT NULL CHECK (position >= 0),
    item_id uuid NOT NULL REFERENCES items ON DELETE CASCADE,
    PRIMARY KEY (playlist_id, position)
);

CREATE INDEX playlist_items_by_item ON playlist_items (item_id);
