-- SPDX-License-Identifier: AGPL-3.0-or-later

ALTER TABLE user_item_data
    ADD COLUMN played boolean NOT NULL DEFAULT false,
    ADD COLUMN last_played_at timestamptz;

-- Earlier versions counted completed views and explicit marks only.
-- Preserve their meaning without inventing timestamps for manual marks.
UPDATE user_item_data SET played = true WHERE play_count > 0;

-- Count only starts missing from the old counter. The old server
-- incremented it on completion, but not on partial plays or stops
-- before the 5% threshold. Use the best available duration to tell
-- early stops from completions. Never revive plays before a reset.
WITH activity AS (
    SELECT p.user_id, p.item_id, max(p.last_seen_at) AS latest,
           count(*) FILTER (WHERE NOT p.reset_resume
                           OR p.position_ticks::numeric * 10000 < f.duration_ns::numeric * 5) AS missing
    FROM playback_sessions p
    JOIN media_files f ON f.id=p.file_id
    LEFT JOIN user_item_data d ON d.user_id=p.user_id AND d.item_id=p.item_id
    WHERE p.state <> 'reserved'
      AND (d.reset_confirmation IS NULL OR p.confirmation > d.reset_confirmation)
    GROUP BY p.user_id, p.item_id
)
INSERT INTO user_item_data AS d(user_id, item_id, play_count, last_played_at)
SELECT user_id, item_id, least(missing, 2147483647)::integer, latest FROM activity
ON CONFLICT (user_id, item_id) DO UPDATE
SET play_count = least(d.play_count::bigint + EXCLUDED.play_count, 2147483647)::integer,
    last_played_at = EXCLUDED.last_played_at;
