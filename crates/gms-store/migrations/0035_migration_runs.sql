-- SPDX-License-Identifier: AGPL-3.0-or-later

-- A source is an opaque local handle. Connection data does not belong here.
CREATE TABLE migration_sources (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 160)
);

-- A queued, current run is a pending rehearsal request. Replacing it keeps
-- the old report intact but invalidates its approval and late worker results.
CREATE TABLE migration_runs (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    source_id uuid NOT NULL REFERENCES migration_sources,
    is_current boolean NOT NULL DEFAULT true,
    state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued','blocked','ready')),
    requested_by uuid REFERENCES users ON DELETE SET NULL,
    requested_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    published_at timestamptz,
    CHECK ((state='queued') = (published_at IS NULL))
);
CREATE UNIQUE INDEX migration_current_run ON migration_runs(source_id) WHERE is_current;

-- NULL means unknown. Inaccessible objects are outside the available count.
CREATE TABLE migration_groups (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    run_id uuid NOT NULL REFERENCES migration_runs,
    account_id uuid NOT NULL,
    account_name text NOT NULL,
    library_id uuid NOT NULL,
    library_name text NOT NULL,
    category text NOT NULL,
    available bigint CHECK (available >= 0),
    inaccessible bigint CHECK (inaccessible >= 0),
    UNIQUE (run_id, account_id, library_id, category)
);

CREATE TABLE migration_entries (
    group_id uuid NOT NULL REFERENCES migration_groups,
    object_id uuid NOT NULL,
    object_name text NOT NULL,
    target_id uuid,
    target_name text,
    outcome text NOT NULL,
    reason text NOT NULL,
    PRIMARY KEY (group_id, object_id),
    CHECK ((target_id IS NULL) = (target_name IS NULL)),
    CHECK (
        (outcome='confirmed' AND reason='matched' AND target_id IS NOT NULL)
        OR (outcome='skipped' AND reason IN ('guest','excluded','unsupported'))
        OR (outcome='inaccessible' AND reason='access_denied' AND target_id IS NULL)
        OR (outcome='conflict' AND reason IN ('ambiguous','unmatched'))
    )
);
CREATE INDEX migration_entry_page ON migration_entries(group_id, object_name, object_id);

-- One durable request per approved report. Only a future worker can process
-- the request. An existing row represents pending work, never completion.
CREATE TABLE migration_final_jobs (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    run_id uuid NOT NULL UNIQUE REFERENCES migration_runs,
    requested_by uuid REFERENCES users ON DELETE SET NULL,
    requested_at timestamptz NOT NULL DEFAULT statement_timestamp()
);
