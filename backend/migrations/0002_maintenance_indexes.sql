CREATE INDEX cleanup_due ON cleanup_jobs(due_at);
CREATE INDEX upload_receiving_started ON upload_requests(started_at)
    WHERE state = 'receiving' AND object_key IS NOT NULL;
CREATE INDEX upload_share ON upload_requests(share_id) WHERE share_id IS NOT NULL;
