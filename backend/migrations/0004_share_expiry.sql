ALTER TABLE shares ADD COLUMN expires_at INTEGER;
CREATE INDEX shares_expiry ON shares(expires_at) WHERE expires_at IS NOT NULL;
