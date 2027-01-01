-- SPDX-License-Identifier: AGPL-3.0-or-later

CREATE TABLE display_preferences (
    user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    client text COLLATE "C" NOT NULL
        CHECK (char_length(client) BETWEEN 1 AND 256 AND btrim(client) <> ''
               AND client !~ '[[:cntrl:]]'),
    id uuid NOT NULL,
    settings jsonb NOT NULL CHECK ((
        jsonb_typeof(settings->'sort_by') = 'string'
        AND jsonb_typeof(settings->'descending') = 'boolean'
        AND jsonb_typeof(settings->'remember_indexing') = 'boolean'
        AND jsonb_typeof(settings->'remember_sorting') = 'boolean'
        AND jsonb_typeof(settings->'vertical') = 'boolean'
        AND jsonb_typeof(settings->'show_sidebar') = 'boolean'
        AND jsonb_typeof(settings->'show_backdrop') = 'boolean'
        AND jsonb_typeof(settings->'custom') = 'object'
        AND NOT jsonb_path_exists(settings, '$.custom.* ? (@.type() != "string" && @.type() != "null")')
    ) IS TRUE),
    PRIMARY KEY (user_id, client, id)
);
