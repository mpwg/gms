-- SPDX-License-Identifier: AGPL-3.0-or-later

-- Fence delayed API responses without holding a lock across network I/O.
ALTER TABLE managed_instances ADD COLUMN revision bigint NOT NULL DEFAULT 0;
