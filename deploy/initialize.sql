-- SPDX-License-Identifier: AGPL-3.0-or-later

-- The application owns only its database. Keep the bootstrap administrator
-- and all file-reading permissions out of the application process.
DO $bootstrap$
DECLARE
    secret text := pg_read_file('/run/secrets/gms_password', 0, 65);
BEGIN
    IF secret !~ '^[0-9a-f]{64}$' THEN
        RAISE EXCEPTION 'Invalid GMS database credential';
    END IF;
    EXECUTE format('CREATE ROLE gms LOGIN PASSWORD %L', secret);
    ALTER DATABASE gms OWNER TO gms;
END
$bootstrap$;
