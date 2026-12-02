use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use anyhow::Context;
use sqlx::SqlitePool;
use tokio::{
    fs,
    sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock, Semaphore, watch},
};

use crate::{
    db,
    shares::{retry, upload},
};

const FREE_MARGIN: u64 = 64 * 1024 * 1024;

pub struct Storage {
    staging: PathBuf,
    objects: PathBuf,
    _instance: File,
    locks: Mutex<HashMap<String, Weak<RwLock<()>>>>,
    reserved: Arc<Mutex<u64>>,
    pub uploads: Arc<Semaphore>,
    pub archives: Arc<Semaphore>,
}

impl Storage {
    pub async fn open(data: &Path) -> anyhow::Result<Self> {
        fs::create_dir_all(data).await?;
        let instance = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(data.join(".serve.lock"))?;
        fs2::FileExt::try_lock_exclusive(&instance)
            .context("Could not lock the data volume. Run one Binbin server per volume.")?;
        let staging = data.join("staging");
        let objects = data.join("objects");
        fs::create_dir_all(&staging).await?;
        fs::create_dir_all(&objects).await?;
        sync_dir(data).await?;
        Ok(Self {
            staging,
            objects,
            _instance: instance,
            locks: Mutex::default(),
            reserved: Arc::default(),
            uploads: Arc::new(Semaphore::new(4)),
            archives: Arc::new(Semaphore::new(8)),
        })
    }

    fn lock(&self, key: &str) -> Arc<RwLock<()>> {
        let mut locks = self.locks.lock().expect("storage lock registry");
        if let Some(lock) = locks.get(key).and_then(Weak::upgrade) {
            return lock;
        }
        // Keep the registry bounded by active streams plus a small backlog of unused names.
        if locks.len() >= 256 {
            locks.retain(|_, lock| lock.strong_count() > 0);
        }
        let lock = Arc::new(RwLock::new(()));
        locks.insert(key.to_owned(), Arc::downgrade(&lock));
        lock
    }

    pub async fn write_guard(&self, key: &str) -> OwnedRwLockWriteGuard<()> {
        self.lock(key).write_owned().await
    }

    pub async fn read_guard(&self, key: &str) -> OwnedRwLockReadGuard<()> {
        self.lock(key).read_owned().await
    }

    pub async fn reserve(&self, bytes: u64) -> io::Result<Reservation> {
        let path = self.staging.clone();
        let accounting = self.reserved.clone();
        tokio::task::spawn_blocking(move || {
            let mut reserved = accounting.lock().expect("disk reservation");
            let available = fs2::available_space(path)?;
            let free = available
                .checked_sub(FREE_MARGIN)
                .and_then(|free| free.checked_sub(*reserved));
            if free.is_none_or(|free| free < bytes) {
                return Err(io::Error::from(io::ErrorKind::StorageFull));
            }
            *reserved += bytes;
            drop(reserved);
            Ok(Reservation { bytes, accounting })
        })
        .await
        .map_err(io::Error::other)?
    }

    pub async fn stage(&self, key: &str) -> io::Result<PathBuf> {
        let path = self.staging.join(key);
        fs::create_dir(&path).await?;
        Ok(path)
    }

    pub async fn publish(&self, key: &str) -> io::Result<()> {
        let staging = self.staging.join(key);
        sync_dir(&staging).await?;
        fs::rename(staging, self.objects.join(key)).await?;
        sync_dir(&self.objects).await?;
        sync_dir(&self.staging).await
    }

    pub async fn file(&self, key: &str, file: &str) -> io::Result<fs::File> {
        fs::File::open(self.objects.join(key).join(file)).await
    }

    pub async fn recover(&self, pool: &SqlitePool) -> anyhow::Result<()> {
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT OR IGNORE INTO cleanup_jobs(object_key) SELECT object_key FROM upload_requests WHERE object_key IS NOT NULL")
            .execute(&mut *tx).await?;
        sqlx::query("UPDATE upload_requests SET state = 'failed', object_key = NULL WHERE state = 'receiving'")
            .execute(&mut *tx).await?;
        tx.commit().await?;

        let live_shares: HashSet<String> =
            sqlx::query_scalar("SELECT id FROM shares WHERE kind = 'files'")
                .fetch_all(pool)
                .await?
                .into_iter()
                .collect();

        let mut orphan_count = 0;
        for (root, published) in [(&self.staging, false), (&self.objects, true)] {
            let mut children = fs::read_dir(root).await?;
            while let Some(entry) = children.next_entry().await? {
                let name = entry.file_name();
                let Some(key) = name.to_str().filter(|key| is_key(key)) else {
                    continue;
                };
                if published && live_shares.contains(key) {
                    continue;
                }
                let job = sqlx::query("INSERT OR IGNORE INTO cleanup_jobs(object_key) VALUES (?)")
                    .bind(key)
                    .execute(pool)
                    .await?;
                orphan_count += job.rows_affected();
            }
        }
        if orphan_count > 0 {
            tracing::info!(
                event = "storage.recovered",
                orphan_count,
                "Queued orphaned storage objects for cleanup"
            );
        }
        Ok(())
    }

    pub async fn maintain(&self, pool: &SqlitePool) -> anyhow::Result<()> {
        let now = db::now();
        let stale: Vec<String> = sqlx::query_scalar(
            "SELECT object_key FROM upload_requests WHERE state = 'receiving' AND started_at < ? AND object_key IS NOT NULL",
        ).bind(now - upload::STALE_AFTER_MS).fetch_all(pool).await?;
        for key in stale {
            if let Ok(_guard) = self.lock(&key).try_write_owned()
                && upload::fail_receive(pool, &key).await?
            {
                tracing::warn!(
                    event = "storage.stale_upload_failed",
                    object_key = %key,
                    "Failed stale upload during maintenance"
                );
            }
        }

        // Deleting an expired files share queues its objects for this cleanup pass.
        let expired = sqlx::query("DELETE FROM shares WHERE expires_at <= ?")
            .bind(now)
            .execute(pool)
            .await?
            .rows_affected();
        if expired > 0 {
            tracing::info!(
                event = "share.expired",
                count = expired,
                "Deleted expired shares"
            );
        }

        let jobs: Vec<(String, u32)> = sqlx::query_as(
            "SELECT object_key, attempts FROM cleanup_jobs WHERE due_at <= ? ORDER BY due_at LIMIT 100",
        ).bind(now).fetch_all(pool).await?;
        for (key, attempts) in jobs {
            // Moving a locked job out of this batch lets later jobs advance.
            let Ok(_guard) = self.lock(&key).try_write_owned() else {
                sqlx::query("UPDATE cleanup_jobs SET due_at = ? WHERE object_key = ?")
                    .bind(now + 2_000)
                    .bind(&key)
                    .execute(pool)
                    .await?;
                continue;
            };
            let still_published = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM shares WHERE id = ? AND kind = 'files')",
            )
            .bind(&key)
            .fetch_one(pool)
            .await?;
            let result = self.remove(&key, still_published).await;
            if let Err(error) = result {
                let delay = 1_000_i64 << attempts.min(10);
                tracing::warn!(
                    event = "storage.cleanup_retry",
                    object_key = %key,
                    attempts,
                    delay_ms = delay,
                    %error,
                    "Cleanup will retry"
                );
                sqlx::query("UPDATE cleanup_jobs SET attempts = attempts + 1, due_at = ? WHERE object_key = ?")
                    .bind(now + delay).bind(&key).execute(pool).await?;
            } else {
                // Keep the job if the CLI revoked the share while only its
                // staging directory was being removed.
                let completed = sqlx::query(
                    "DELETE FROM cleanup_jobs WHERE object_key = ? AND (
                         NOT ? OR EXISTS(SELECT 1 FROM shares WHERE id = cleanup_jobs.object_key AND kind = 'files')
                     )",
                )
                .bind(&key)
                .bind(still_published)
                .execute(pool)
                .await?;
                if completed.rows_affected() != 0 {
                    tracing::info!(
                        event = "storage.cleanup_completed",
                        object_key = %key,
                        still_published,
                        "Completed storage cleanup job"
                    );
                }
            }
        }
        sqlx::query("DELETE FROM upload_requests WHERE state != 'receiving' AND key_time < ?")
            .bind(now - retry::WINDOW_MS)
            .execute(pool)
            .await?;
        sqlx::query("DELETE FROM paste_requests WHERE key_time < ?")
            .bind(now - retry::WINDOW_MS)
            .execute(pool)
            .await?;
        sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
            .bind(now)
            .execute(pool)
            .await?;
        Ok(())
    }

    async fn remove(&self, key: &str, still_published: bool) -> io::Result<()> {
        if !is_key(key) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid cleanup key",
            ));
        }
        for root in
            std::iter::once(&self.staging).chain((!still_published).then_some(&self.objects))
        {
            let path = root.join(key);
            match fs::symlink_metadata(&path).await {
                Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path).await?,
                Ok(_) => fs::remove_file(path).await?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            // A previous attempt may have removed the entry before its sync failed.
            sync_dir(root).await?;
        }
        Ok(())
    }

    pub async fn worker(self: Arc<Self>, pool: SqlitePool, mut shutdown: watch::Receiver<bool>) {
        if *shutdown.borrow() {
            return;
        }
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                _ = interval.tick() => {
                    if let Err(error) = self.maintain(&pool).await {
                        tracing::warn!(
                            event = "storage.maintenance_failed",
                            %error,
                            "Storage maintenance failed"
                        );
                    }
                }
            }
        }
    }
}

fn is_key(key: &str) -> bool {
    key.len() == 32
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

async fn sync_dir(path: &Path) -> io::Result<()> {
    fs::File::open(path).await?.sync_all().await
}

pub struct Reservation {
    bytes: u64,
    accounting: Arc<Mutex<u64>>,
}

impl Reservation {
    // Only release file bytes after they have reached the filesystem. Until
    // sync, its free-space report may still count delayed allocations as free.
    pub fn written(&mut self, bytes: u64) {
        let released = bytes.min(self.bytes);
        if released == 0 {
            return;
        }
        self.bytes -= released;
        *self.accounting.lock().expect("disk reservation") -= released;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.written(self.bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cleanup_requires_sync_even_when_the_entry_is_already_absent() {
        let data = tempfile::tempdir().unwrap();
        let storage = Storage::open(data.path()).await.unwrap();
        let key = "0123456789abcdef0123456789abcdef";
        fs::remove_dir(&storage.staging).await.unwrap();
        let error = storage.remove(key, false).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);

        fs::create_dir(&storage.staging).await.unwrap();
        storage.remove(key, false).await.unwrap();
    }

    #[test]
    fn reservation_releases_accounted_bytes_and_clamps_over_release() {
        let accounting = Arc::new(Mutex::new(100));
        let mut reservation = Reservation {
            bytes: 60,
            accounting: accounting.clone(),
        };
        reservation.written(25);
        assert_eq!(*accounting.lock().unwrap(), 75);
        reservation.written(100);
        assert_eq!(*accounting.lock().unwrap(), 40);
        drop(reservation);
        assert_eq!(*accounting.lock().unwrap(), 40);

        let partial = Reservation {
            bytes: 40,
            accounting: accounting.clone(),
        };
        drop(partial);
        assert_eq!(*accounting.lock().unwrap(), 0);
    }
}
