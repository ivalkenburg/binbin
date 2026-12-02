use binbin::{
    cli::{self, Args, Command},
    logging,
    web::{self, AppState},
};
use clap::Parser;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    args.config.validate()?;
    match args.command.unwrap_or(Command::Serve) {
        Command::Serve => {
            logging::init(args.config.log_format);
            serve(args.config).await
        }
        Command::User { command } => cli::users(&args.config, command).await,
    }
}

async fn serve(config: binbin::config::Config) -> anyhow::Result<()> {
    let log_format = config.log_format;
    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    let app = AppState::new(config).await?;
    let shutdown_state = app.clone();
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(app.storage.clone().worker(app.db.clone(), stop_rx));
    let address = listener.local_addr()?;
    tracing::info!(
        event = "server.start",
        version = binbin::VERSION,
        %address,
        log_format = ?log_format,
        "Binbin listening"
    );
    let result = axum::serve(listener, web::router(app))
        .with_graceful_shutdown(shutdown())
        .await;
    let _ = stop_tx.send(true);
    let _ = worker.await;
    shutdown_state.close().await;
    result?;
    tracing::info!(event = "server.stopped", "Binbin stopped");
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
    tracing::info!(event = "server.shutdown_started", "Binbin shutting down");
}
