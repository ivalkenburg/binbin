use std::io::{self, BufRead, Read, Write};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use sqlx::SqlitePool;

use crate::{auth, config::Config, db};

#[derive(Parser)]
#[command(version = crate::VERSION)]
pub struct Args {
    #[command(flatten)]
    pub config: Config,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    Serve,
    User {
        #[command(subcommand)]
        command: UserCommand,
    },
}

#[derive(Subcommand)]
pub enum UserCommand {
    Add {
        username: String,
        #[arg(long)]
        password_stdin: bool,
    },
    List,
    Passwd {
        username: String,
        #[arg(long)]
        password_stdin: bool,
    },
    Delete {
        username: String,
        #[arg(long, short)]
        yes: bool,
    },
}

fn name(input: &str) -> Result<String> {
    auth::username(input)
        .context("Username must be 1 to 64 letters, digits, dots, underscores or hyphens")
}

fn password(stdin: bool) -> Result<String> {
    if stdin {
        let mut bytes = Vec::new();
        io::stdin()
            .lock()
            .take((auth::PASSWORD_BYTES + 3) as u64)
            .read_until(b'\n', &mut bytes)?;
        let line = bytes.strip_suffix(b"\n").map_or(bytes.as_slice(), |line| {
            line.strip_suffix(b"\r").unwrap_or(line)
        });
        ensure!(
            (1..=auth::PASSWORD_BYTES).contains(&line.len()),
            "Password must be 1 to {} bytes",
            auth::PASSWORD_BYTES
        );
        return String::from_utf8(line.to_vec()).context("Password must be valid UTF-8");
    }
    let first = rpassword::prompt_password("Password: ")?;
    ensure!(
        first == rpassword::prompt_password("Confirm password: ")?,
        "Passwords do not match"
    );
    Ok(first)
}

pub async fn users(config: &Config, command: UserCommand) -> Result<()> {
    let pool = db::open(&config.data_dir).await?;
    manage(&pool, command).await?;
    pool.close().await;
    Ok(())
}

async fn manage(pool: &SqlitePool, command: UserCommand) -> Result<()> {
    match command {
        UserCommand::Add {
            username,
            password_stdin,
        } => {
            let name = name(&username)?;
            ensure!(
                !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM users WHERE username = ?)"
                )
                .bind(&name)
                .fetch_one(pool)
                .await?,
                "User {name} already exists"
            );
            let hash = auth::hash_password(password(password_stdin)?).await?;
            sqlx::query("INSERT INTO users (id, username, password_hash) VALUES (?, ?, ?)")
                .bind(uuid::Uuid::new_v4().simple().to_string())
                .bind(&name)
                .bind(hash)
                .execute(pool)
                .await
                .context("Could not add user. Check whether the username is already in use.")?;
            println!("Added {name}.");
        }
        UserCommand::List => {
            let users: Vec<(String, String, i64)> = sqlx::query_as(
                "SELECT username, id, (SELECT count(*) FROM shares WHERE owner_id = users.id AND (expires_at IS NULL OR expires_at > ?)) FROM users ORDER BY username",
            ).bind(db::now()).fetch_all(pool).await?;
            println!("USERNAME\tID\tSHARES");
            for (name, id, count) in users {
                println!("{name}\t{id}\t{count}");
            }
        }
        UserCommand::Passwd {
            username,
            password_stdin,
        } => {
            let name = name(&username)?;
            ensure!(
                sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM users WHERE username = ?)"
                )
                .bind(&name)
                .fetch_one(pool)
                .await?,
                "User {name} does not exist"
            );
            let hash = auth::hash_password(password(password_stdin)?).await?;
            ensure!(
                auth::set_password(pool, &name, hash).await?,
                "User {name} does not exist"
            );
            println!("Changed the password for {name} and revoked their sessions.");
        }
        UserCommand::Delete { username, yes } => {
            let name = name(&username)?;
            let (id, count): (String, i64) = sqlx::query_as(
                "SELECT id, (SELECT count(*) FROM shares WHERE owner_id = users.id AND (expires_at IS NULL OR expires_at > ?)) FROM users WHERE username = ?",
            ).bind(db::now()).bind(&name).fetch_optional(pool).await?.with_context(|| format!("User {name} does not exist"))?;
            println!("Deleting {name} will revoke {count} active share(s) and all their sessions.");
            if !yes {
                print!("Delete {name}? [y/N] ");
                io::stdout().flush()?;
                let mut answer = String::new();
                io::stdin().lock().take(64).read_line(&mut answer)?;
                if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                    println!("Deletion canceled.");
                    return Ok(());
                }
            }
            ensure!(
                auth::revoke_user(pool, &id).await?,
                "User {name} was already deleted"
            );
            println!("Deleted {name}.");
        }
    }
    Ok(())
}
