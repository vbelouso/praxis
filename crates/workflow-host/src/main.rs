// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

#![forbid(unsafe_code)]

//! Minimal CLI for the independently composed Praxis host.

use std::process::ExitCode;

use clap::Parser;
use praxis_core::config::{Config, ConfigFile};

/// Run Praxis with filters owned by this repository.
#[derive(Parser)]
#[command(name = "praxis", version)]
struct Cli {
    /// Path to a Praxis YAML configuration.
    #[arg(short = 'c', long = "config")]
    config: String,
}

/// Load a single configuration snapshot for serving and optional reload.
fn load_config(path: &str) -> (Config, ConfigFile) {
    let config_file = ConfigFile::read(std::path::Path::new(path)).unwrap_or_else(|error| praxis::fatal(&error));
    let config = praxis::with_bootstrap_logging(|| {
        Config::from_config_file_or(Some(&config_file), praxis_core::config::DEFAULT_CONFIG)
    })
    .unwrap_or_else(|error| praxis::fatal(&error));
    (config, config_file)
}

/// Initialize upstream runtime services and start the composed proxy.
fn main() -> ExitCode {
    praxis::install_crypto_provider();
    let cli = Cli::parse();
    let (config, config_file) = load_config(&cli.config);
    let tracing_guard = praxis::init_tracing(&config).unwrap_or_else(|error| praxis::fatal(&error));
    let log_output = config.runtime.logging.output;
    let log_level = Some(tracing_guard.log_level_state());
    let result = praxis::try_run_server_with_composition(
        config,
        praxis_workflow_host::composition(),
        Some(config_file),
        log_level,
    );
    let status = result.map_or_else(|error| praxis::report_fatal(&error, log_output), |()| ExitCode::SUCCESS);
    drop(tracing_guard);
    status
}
