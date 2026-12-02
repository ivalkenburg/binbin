CREATE TABLE paste_requests (
    owner_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    retry_key TEXT NOT NULL,
    key_time INTEGER NOT NULL,
    share_id TEXT REFERENCES shares(id) ON DELETE SET NULL,
    PRIMARY KEY (owner_id, retry_key)
);
CREATE INDEX paste_requests_expiry ON paste_requests(key_time);
CREATE INDEX paste_requests_share ON paste_requests(share_id) WHERE share_id IS NOT NULL;
