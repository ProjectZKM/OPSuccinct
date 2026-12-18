-- Who holds a chain lock: a service refreshes and releases only its own, and
-- notices when another took it over.
ALTER TABLE chain_locks ADD COLUMN owner TEXT NOT NULL DEFAULT '';
