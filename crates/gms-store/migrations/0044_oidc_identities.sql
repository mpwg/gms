-- SPDX-License-Identifier: AGPL-3.0-or-later

-- OIDC identifiers are case-sensitive. In UTF-8 only ASCII characters
-- have a one-byte encoding. Removing local credentials ends the link.
CREATE TABLE oidc_identities (
    issuer text COLLATE "C" NOT NULL CHECK (octet_length(issuer) BETWEEN 1 AND 2048),
    subject text COLLATE "C" NOT NULL CHECK (
        octet_length(subject) BETWEEN 1 AND 255 AND char_length(subject) = octet_length(subject)
    ),
    user_id uuid NOT NULL REFERENCES credentials(user_id) ON DELETE CASCADE,
    PRIMARY KEY (issuer, subject),
    UNIQUE (user_id, issuer)
);
