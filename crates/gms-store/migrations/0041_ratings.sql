-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Existing items start unrated. False is an explicit dislike.
ALTER TABLE user_item_data ADD COLUMN likes boolean;
