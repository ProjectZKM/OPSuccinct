-- Requests are made under a proof configuration of the settlement
-- (`L1Settlement.proofConfigs`), and the range proofs commit a configuration
-- hash of their own. Rows of before name no proof configuration and are
-- ignored.
ALTER TABLE requests RENAME COLUMN rollup_config_hash TO config_hash;
ALTER TABLE requests ADD COLUMN proof_config_hash BYTEA NOT NULL DEFAULT '\x';
