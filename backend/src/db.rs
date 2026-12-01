use std::{
    fs::OpenOptions,
    io,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};

pub async fn open(data: &Path) -> anyhow::Result<SqlitePool> {
    tokio::fs::create_dir_all(data).await?;
    // SQLx's SQLite migrator does not serialize its migration inventory across
    // processes. The server and account CLI can open the same volume at once.
    let lock_path = data.join(".migrate.lock");
    let _migration_lock = tokio::task::spawn_blocking(move || -> io::Result<_> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock_path)?;
        fs2::FileExt::lock_exclusive(&file)?;
        Ok(file)
    })
    .await??;
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(data.join("binbin.sqlite3"))
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .synchronous(SqliteSynchronous::Full)
                .busy_timeout(Duration::from_secs(5))
                .foreign_keys(true),
        )
        .await?;
    sqlx::migrate!().run(&pool).await?;
    Ok(pool)
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before Unix epoch")
        .as_millis() as i64
}
