-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Share the same predicate across list, count and direct lookups.
CREATE FUNCTION gms_readable_libraries(actor uuid)
    RETURNS TABLE(id uuid, name text, kind text)
    LANGUAGE sql STABLE STRICT
    BEGIN ATOMIC
        SELECT l.id, l.name, l.kind
        FROM users u CROSS JOIN libraries l
        WHERE u.id = actor AND u.enabled AND
            (u.role = 'admin' OR EXISTS (
                SELECT FROM library_grants g WHERE g.user_id = u.id AND g.library_id = l.id
            ));
    END;
