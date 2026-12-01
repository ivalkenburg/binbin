use binbin::{
    cli::{self, Args, Command},
    web::{self, AppState},
};
use clap::Parser;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    args.config.validate()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "binbin=info".into()),
        )
        .init();
    match args.command.unwrap_or(Command::Serve) {
        Command::Serve => serve(args.config).await,
        Command::User { command } => cli::users(&args.config, command).await,
    }
}

async fn serve(config: binbin::config::Config) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    let app = AppState::new(config).await?;
    let db = app.db.clone();
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(app.storage.clone().worker(db.clone(), stop_rx));
    tracing::info!(address = %listener.local_addr()?, "Binbin listening");
    let result = axum::serve(listener, web::router(app))
        .with_graceful_shutdown(shutdown())
        .await;
    let _ = stop_tx.send(true);
    let _ = worker.await;
    db.close().await;
    result?;
    Ok(())
}

async fn shutdown() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("register SIGTERM handler");
        tokio::select! {
            _ = term.recv() => {},
            _ = tokio::signal::ctrl_c() => {},
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}
