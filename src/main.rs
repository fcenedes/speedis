mod auth;
mod bff;
mod breaker;
mod cache;
mod config;
mod metrics;
mod origin;
mod server;
mod store;

use anyhow::{Result, ensure};

fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let local = (!config::from_redis())
        .then(config::local_main)
        .transpose()?;
    let (config, origins) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(config::load(local))?;
    let level = match config.fastify.logger["level"].as_str() {
        Some("fatal") => "error",
        Some(level) => level,
        None if config.fastify.logger == serde_json::Value::Bool(false) => "off",
        None => "info",
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(level));
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let workers = config
        .max_number_of_workers
        .unwrap_or(available)
        .min(available);
    ensure!(workers > 0, "maxNumberOfWorkers must be positive");
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()?
        .block_on(server::serve(config, origins))
}

#[cfg(test)]
mod tests;
