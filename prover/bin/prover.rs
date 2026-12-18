use clap::Parser;
use metis_prover::{config::Config, service::Service};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenv::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let config = Config::parse();
    let mut service = Service::new(config).await?;
    let signal = tokio::select! {
        result = service.run() => return result,
        signal = stop_signal() => signal?,
    };

    // Told to stop: the next service takes the lock at once instead of
    // waiting for this one's to lapse. Proofs under way are asked again by
    // the next service, as after any stop.
    tracing::info!(signal, "stopping, the lock is released");
    service.release_lock().await
}

/// The name of the signal that asks the service to stop, once it arrives.
async fn stop_signal() -> std::io::Result<&'static str> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(tokio::select! {
        _ = terminate.recv() => "SIGTERM",
        _ = interrupt.recv() => "SIGINT",
    })
}
