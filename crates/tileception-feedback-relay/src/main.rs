use std::{net::TcpListener, process::ExitCode, sync::Arc, time::Duration};

use tileception_feedback_relay::{config::Config, server::Relay};

/// For the container's health check, which has no curl to use.
fn healthcheck() -> ExitCode {
    let listen = std::env::var("RELAY_LISTEN").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let port = listen.rsplit(':').next().unwrap_or("8080");
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(3))).build().into();
    match agent.get(format!("http://127.0.0.1:{port}/healthz")).call() {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("unhealthy: {error}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("--healthcheck") {
        return healthcheck();
    }
    let started = Config::from_env(|name| std::env::var(name).ok()).and_then(|config| {
        let listen = config.listen.clone();
        let summary = format!(
            "filing in {} with labels {:?}, pictures at {}/s/, client address from {}",
            config.repository,
            config.labels,
            config.public_url,
            config.proxy_header.as_deref().unwrap_or("the connection"),
        );
        let relay = Relay::new(config)?;
        let listener = TcpListener::bind(&listen).map_err(|error| format!("{listen}: {error}"))?;
        eprintln!("tileception-feedback-relay listening on {listen}: {summary}");
        Ok((Arc::new(relay), listener))
    });
    match started {
        Ok((relay, listener)) => {
            let _ = relay.serve(listener).join();
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("tileception-feedback-relay: {error}");
            ExitCode::FAILURE
        }
    }
}
