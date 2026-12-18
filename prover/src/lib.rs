//! Prover service for Metis settlement: watches L1Settlement, proves Batches
//! with the DA, signature, range and aggregation guests and submits `acceptRange`.
pub mod blobs;
pub mod config;
pub mod contracts;
pub mod db;
pub mod history;
pub mod inputs;
pub mod l1;
pub mod metis_rpc;
pub mod proof_config;
pub mod proving;
pub mod publications;
pub mod service;

/// The HTTP client of the Metis node and the Beacon API. A node that stops
/// answering fails the request instead of holding its proof slot for ever.
pub(crate) fn http_client() -> reqwest::Client {
    use std::time::Duration;
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .build()
        .expect("static client configuration")
}
