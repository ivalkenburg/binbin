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
        let mut line = String::new();
        io::stdin().lock().take(1027).read_line(&mut line)?;
        return Ok(line
            .strip_suffix('\n')
            .map_or(line.as_str(), |line| {
                line.strip_suffix('\r').unwrap_or(line)
            })
            .to_owned());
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
                io::stdin().read_line(&mut answer)?;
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
