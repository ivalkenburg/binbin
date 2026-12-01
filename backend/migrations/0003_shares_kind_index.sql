CREATE INDEX shares_owner_kind_recent ON shares(owner_id, kind, created_at DESC, id DESC);
