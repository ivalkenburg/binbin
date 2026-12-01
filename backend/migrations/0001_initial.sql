CREATE TABLE users (
    id TEXT PRIMARY KEY NOT NULL,
    username TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL
);

CREATE TABLE sessions (
    digest BLOB PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL
);
CREATE INDEX sessions_user ON sessions(user_id);
CREATE INDEX sessions_expiry ON sessions(expires_at);

CREATE TABLE shares (
    id TEXT PRIMARY KEY NOT NULL,
    owner_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    search_title TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('files', 'paste')),
    created_at INTEGER NOT NULL,
    file_count INTEGER NOT NULL DEFAULT 0,
    total_bytes INTEGER NOT NULL DEFAULT 0,
    has_folders INTEGER NOT NULL DEFAULT 0,
    line_count INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX shares_owner_recent ON shares(owner_id, created_at DESC, id DESC);

CREATE TABLE pastes (
    share_id TEXT PRIMARY KEY NOT NULL REFERENCES shares(id) ON DELETE CASCADE,
    body TEXT NOT NULL,
    language TEXT NOT NULL
);

CREATE TABLE share_entries (
    id TEXT PRIMARY KEY NOT NULL,
    share_id TEXT NOT NULL REFERENCES shares(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('file', 'directory')),
    size INTEGER NOT NULL,
    file_key TEXT,
    UNIQUE (share_id, path)
);

CREATE TABLE upload_requests (
    owner_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    retry_key TEXT NOT NULL,
    key_time INTEGER NOT NULL,
    started_at INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('receiving', 'failed', 'committed')),
    object_key TEXT,
    share_id TEXT REFERENCES shares(id) ON DELETE SET NULL,
    PRIMARY KEY (owner_id, retry_key)
);
CREATE INDEX upload_expiry ON upload_requests(key_time);
CREATE UNIQUE INDEX upload_object ON upload_requests(object_key) WHERE object_key IS NOT NULL;

CREATE TABLE cleanup_jobs (
    object_key TEXT PRIMARY KEY NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    due_at INTEGER NOT NULL DEFAULT 0
);

CREATE TRIGGER cleanup_deleted_share AFTER DELETE ON shares WHEN OLD.kind = 'files'
BEGIN
    INSERT OR IGNORE INTO cleanup_jobs(object_key) VALUES (OLD.id);
END;

CREATE TRIGGER cleanup_deleted_upload AFTER DELETE ON upload_requests WHEN OLD.object_key IS NOT NULL
BEGIN
    INSERT OR IGNORE INTO cleanup_jobs(object_key) VALUES (OLD.object_key);
END;
