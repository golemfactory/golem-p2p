//! Measures yagna's old network library, ya-relay, the way
//! `smoltcp-experiments listen|dial` measures golem-p2p: a relay server and
//! two nodes as separate processes on real UDP sockets, bulk data on one
//! channel for a set time, request latency alone or beside it, one JSON
//! line per run with the same field names. See
//! `docs/ya-relay-comparison.md`, section 8.

use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use serde_json::json;

mod counters;
mod fakevm;
mod nat;
mod node;
mod report;
// The TCP counters of smoltcp-experiments, from the same source file, so
// that both tools classify retransmissions with the same rules.
#[allow(dead_code)]
#[path = "../../smoltcp-experiments/src/sniffer.rs"]
mod sniffer;
mod vmkernel;
mod vpn;

/// The stack whose rules `sniffer` applies (smoltcp-experiments'
/// `TcpStack`: smoltcp 0.14, smoltcp 0.8.1, Linux).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TcpStack {
    #[default]
    V014,
    V081,
    Kernel,
}

#[derive(Parser)]
#[command(about = "Measures ya-relay as smoltcp-experiments measures golem-p2p")]
struct Cli {
    /// Log filter (`env_logger` syntax), e.g. `info` or
    /// `ya_relay_client=debug`.
    #[arg(long, global = true, default_value = "warn")]
    log: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// The relay server of the measured revision, run as its binary runs it
    /// but without its metrics and web endpoints. The arguments are the
    /// server's own, e.g. `-- --listen-on 127.0.0.1:7477`.
    Server {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// A port-restricted NAT in front of one node, for relayed runs.
    Nat {
        /// Inside address: the node's relay address.
        #[arg(long)]
        listen: SocketAddr,
        /// The relay server.
        #[arg(long)]
        server: SocketAddr,
        /// Receive and send buffer of both sockets.
        #[arg(long, default_value = "4MiB", value_parser = node::parse_bytes)]
        socket_buffer: u64,
    },
    /// The listening node: prints a `ready` line with its node ID, then
    /// serves the runs dialers ask for, one at a time.
    Listen {
        #[command(flatten)]
        node: node::NodeArgs,
        /// Exit after this many runs (exit code 0 only if all completed).
        #[arg(long)]
        runs: Option<u32>,
        /// Exit after this long.
        #[arg(long, value_parser = humantime::parse_duration)]
        duration: Option<Duration>,
        /// The Unix socket of the VM's kernel agent (`smoltcp-experiments
        /// kernel-agent` in the VM's namespace), for VPN runs with
        /// `--vm kernel`.
        #[arg(long, value_name = "SOCKET")]
        vm_agent: Option<std::path::PathBuf>,
    },
    /// For tests without network namespaces only: a stand-in for the VM's
    /// kernel agent (`--vm-agent`) that passes a socket pair instead of a
    /// TAP device and answers with the smoltcp stand-in instead of Linux.
    FakeVmAgent {
        /// The Unix socket to serve the listener on.
        #[arg(long)]
        socket: std::path::PathBuf,
        /// Taken for the real agent's sake, not used.
        #[arg(long)]
        device: Option<String>,
        /// Write this process's ID here once the socket listens.
        #[arg(long)]
        pid_file: Option<std::path::PathBuf>,
    },
    /// The dialing node: connects to a listener, makes one run and prints
    /// its report as one JSON line.
    Dial {
        #[command(flatten)]
        dial: node::DialArgs,
        #[command(flatten)]
        run: node::RunArgs,
    },
}

/// Resolves on SIGINT or SIGTERM.
pub async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

fn server(args: Vec<String>) -> anyhow::Result<()> {
    let config = ya_relay_server::Config::try_parse_from(
        std::iter::once("ya-relay-server".to_string()).chain(args),
    )?;
    actix_rt::System::new().block_on(async move {
        let _server = ya_relay_server::run(&config).await?;
        println!(
            "{}",
            json!({
                "event": "ready",
                "role": "server",
                "pid": std::process::id(),
                "addr": config.server.address,
                "workers": config.server.workers,
            })
        );
        shutdown_signal().await;
        Ok(())
    })
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let filter = std::env::var("RUST_LOG").unwrap_or(cli.log.clone());
    env_logger::Builder::new()
        .parse_filters(&filter)
        .format_timestamp_millis()
        .init();
    let r: anyhow::Result<bool> = match cli.cmd {
        Cmd::Server { args } => server(args).map(|()| true),
        Cmd::Nat {
            listen,
            server,
            socket_buffer,
        } => nat::run(listen, server, socket_buffer as usize).map(|()| true),
        Cmd::Listen {
            node,
            runs,
            duration,
            vm_agent,
        } => actix_rt::System::new().block_on(node::listen(&node, runs, duration, vm_agent)),
        Cmd::Dial { dial, run } => actix_rt::System::new().block_on(node::dial(&dial, &run)),
        Cmd::FakeVmAgent {
            socket, pid_file, ..
        } => actix_rt::System::new()
            .block_on(fakevm::serve(&socket, pid_file))
            .map(|()| true),
    };
    match r {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(3),
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
