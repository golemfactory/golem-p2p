//! `smoltcp-experiments`: how fast the smoltcp TCP stack runs when golem-p2p
//! carries its packets, against the same workload on plain golem-p2p
//! streams. See README.md.
//!
//! ```text
//! smoltcp-experiments local --mtu 1500 --buffer 4MiB --delay 18ms
//! smoltcp-experiments listen --relay https://relay.example:443 > ready.json
//! smoltcp-experiments dial --relay https://relay.example:443 --peer-record @record.hex \
//!     --carrier stream --mtu 9000 --buffer 4MiB --direction both
//! smoltcp-experiments sim --scenario scenarios/pair.toml --set carrier.kind=datagram
//! ```

#![forbid(unsafe_code)]

mod carrier;
mod kernel;
mod link;
mod local;
mod mem;
mod node;
mod raw;
mod report;
mod residency;
mod routed;
mod router;
mod router081;
mod scenario;
mod sim;
mod sniffer;
mod spec;
mod stack;

use std::{path::PathBuf, process::ExitCode, time::Duration};

use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use serde_json::json;

// The stack whose rules `sniffer` applies.
use crate::scenario::TcpStack;
use crate::spec::{Carrier, Cc, Direction, Requests, RunSpec, Tcp};

// The `alloc-count` feature: every allocation counted, for the memory
// measurements of `mem-run` (mem/probe.rs). The system allocator below.
#[cfg(feature = "alloc-count")]
#[global_allocator]
static ALLOC: alloc_count::Counting = alloc_count::Counting;

#[derive(Parser)]
#[command(version, about = "smoltcp over golem-p2p: throughput experiments")]
struct Cli {
    /// Worker threads of the tokio runtime. One thread runs the stack, the
    /// carrier and QUIC with the fewest cross-thread wakeups (on loopback,
    /// 32 workers cost several times the CPU per byte). Default 1; `sim`:
    /// the scenario's `run.threads`.
    #[arg(long, global = true)]
    threads: Option<usize>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Both ends in this process over an in-memory pipe (no golem-p2p).
    Local {
        #[command(flatten)]
        run: RunArgs,
        /// One-way delay of the pipe, e.g. `18ms` (no bandwidth limit).
        #[arg(long, default_value = "0ms", value_parser = spec::parse_duration)]
        delay: Duration,
        /// Bytes each direction of the pipe holds before the writer waits.
        #[arg(long, default_value = "1MiB", value_parser = spec::parse_bytes)]
        pipe: u64,
    },
    /// The listening end: prints a `ready` line with its record on stdout,
    /// then serves the runs dialers ask for, one at a time.
    Listen {
        #[command(flatten)]
        node: node::NodeArgs,
        /// Exit after this long (default: until SIGINT or SIGTERM).
        #[arg(long, value_parser = spec::parse_duration)]
        duration: Option<Duration>,
        /// Keep the latest record (hex) in this file.
        #[arg(long)]
        record_file: Option<PathBuf>,
        /// Exit after this many runs; the exit code is 0 only if all of
        /// them completed at both ends (3 if not, or if fewer came in time).
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        runs: Option<u32>,
        /// Refuse streams of any other node.
        #[arg(long, value_name = "NODE_ID")]
        accept_from: Option<golem_p2p::NodeId>,
        /// The Unix socket of a kernel agent, for runs of the router
        /// carrier whose listener runs the kernel's TCP
        /// (`node.1.tcp.stack = "kernel"`; a Linux build with the `kernel`
        /// feature).
        #[arg(long, value_name = "SOCKET")]
        kernel_agent: Option<PathBuf>,
    },
    /// Write a new secret identity key (hex, for `--key`) to a file that
    /// does not exist yet, and print its node ID.
    Keygen {
        #[arg(long)]
        out: PathBuf,
    },
    /// The agent of a kernel node, in the node's network namespace (started
    /// by kernel-netns.sh; `sim` talks to it).
    #[cfg(all(feature = "kernel", target_os = "linux"))]
    KernelAgent(kernel::AgentArgs),
    /// The dialing end: connects to a listener, then runs the workload with
    /// it and prints one JSON line per run.
    Dial {
        #[command(flatten)]
        dial: Box<node::DialArgs>,
        /// stream: smoltcp's packets on one golem-p2p stream; raw: the bytes
        /// on golem-p2p streams, one per connection. Several (`raw,stream`):
        /// the runs of each, in this order, on the same connection.
        #[arg(long, value_enum, value_delimiter = ',', default_value = "stream")]
        carrier: Vec<Carrier>,
        #[command(flatten)]
        run: RunArgs,
    },
    /// Memory per connection, the providers: endpoints that serve
    /// `mem-run`, one `ready` line each on stdout (docs/memory-tuning.md).
    MemHost(mem::host::HostArgs),
    /// Memory per connection, the requestor: connects to `mem-host`'s
    /// providers, runs the workload in phases and prints one JSON record
    /// with its memory at every step (docs/memory-tuning.md).
    MemRun(Box<mem::run::RunArgs>),
    /// Checks the counting allocator (feature `alloc-count`) against
    /// allocations of known size; exit 0 if it counts them exactly.
    MemCheck,
    /// A whole scenario in this process: nodes on a simulated network, each
    /// with a smoltcp interface, their packets carried over golem-p2p
    /// between them, and TCP transfers between the nodes. One JSON line per
    /// run on stdout.
    Sim(sim::SimArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Directions {
    Upload,
    Download,
    /// An upload run, then a download run.
    Both,
}

/// The workload and the smoltcp settings.
#[derive(Args, Debug, Clone)]
struct RunArgs {
    /// upload: the dialer (in `local`: end A) sends, the listener sinks;
    /// download: the reverse.
    #[arg(long, value_enum, default_value = "upload")]
    direction: Directions,
    /// TCP connections (raw: streams) at once; 0 with `--requests`: no
    /// workload, requests only.
    #[arg(long, default_value_t = 1)]
    conns: usize,
    /// Every connection sends for this long.
    #[arg(long, default_value = "10s", value_parser = spec::parse_duration)]
    duration: Duration,
    /// Stop earlier once all connections together sent this much, e.g.
    /// `256MiB`.
    #[arg(long, value_parser = spec::parse_bytes)]
    amount: Option<u64>,
    /// IP MTU of the virtual link (MSS = MTU - 40).
    #[arg(long, default_value_t = 1500)]
    mtu: usize,
    /// Receive and transmit buffer of every TCP socket. The receive buffer
    /// is the largest window (window scaling follows from it).
    #[arg(long, default_value = "512KiB", value_parser = spec::parse_bytes)]
    buffer: u64,
    /// Receive buffer, if it should differ from `--buffer`.
    #[arg(long, value_parser = spec::parse_bytes)]
    rx_buffer: Option<u64>,
    /// Transmit buffer, if it should differ from `--buffer`.
    #[arg(long, value_parser = spec::parse_bytes)]
    tx_buffer: Option<u64>,
    /// Congestion control of the TCP sockets.
    #[arg(long, value_enum, default_value = "none")]
    cc: Cc,
    /// Nagle's algorithm (`on`, smoltcp's default, or `off`).
    #[arg(long, default_value = "on", value_parser = spec::parse_on_off, action = ArgAction::Set)]
    nagle: bool,
    /// Delayed ACK timeout, or `off` (smoltcp's default: 10ms).
    #[arg(long, default_value = "10ms", value_parser = parse_ack_delay)]
    ack_delay: AckDelay,
    /// IP and TCP checksums (`on` or `off`).
    #[arg(long, default_value = "on", value_parser = spec::parse_on_off, action = ArgAction::Set)]
    checksums: bool,
    /// Bytes queued between each stack and its carrier, per direction,
    /// before the stack is refused transmit tokens.
    #[arg(long, default_value = "256KiB", value_parser = spec::parse_bytes)]
    queue: u64,
    /// Send a known pattern and check every received byte (costs CPU).
    #[arg(long)]
    verify: bool,
    /// Request latency beside the workload (`dial` only): the dialer opens
    /// a new stream per request (as yagna's golem-p2p branch does for each
    /// GSB call), writes `--request-size` bytes and finishes it, and the
    /// listener answers with `--response-size` bytes; one request at a
    /// time, a new one every `--request-interval` (at once if the answer
    /// came later). Reported as `requests` (milliseconds).
    #[arg(long)]
    requests: bool,
    #[arg(long, default_value = "100", value_parser = spec::parse_bytes)]
    request_size: u64,
    #[arg(long, default_value = "1000", value_parser = spec::parse_bytes)]
    response_size: u64,
    #[arg(long, default_value = "20ms", value_parser = spec::parse_duration)]
    request_interval: Duration,
    /// Runs of each direction.
    #[arg(long, default_value_t = 1)]
    repeat: u32,
    /// Free text copied into the JSON lines (e.g. the cell of a matrix).
    #[arg(long)]
    label: Option<String>,
    /// A setting of the router carrier, as `sim` takes it (`tcp.stack=0.8.1`,
    /// `carrier.kind="stream-drop"`, `node.1.tcp.cc=cubic`; node 0 is the
    /// dialer, node 1 the listener). Repeat for several. The other options
    /// of the TCP sockets (`--mtu`, `--buffer`, ...) do not apply to it.
    #[arg(long = "set", value_name = "KEY=VALUE")]
    sets: Vec<String>,
}

impl RunArgs {
    /// The runs to make, in order.
    fn specs(&self, carrier: Carrier) -> Result<Vec<RunSpec>, String> {
        let dirs: &[Direction] = match self.direction {
            Directions::Upload => &[Direction::Upload],
            Directions::Download => &[Direction::Download],
            Directions::Both => &[Direction::Upload, Direction::Download],
        };
        let size = |v: u64| usize::try_from(v).map_err(|_| "size too large".to_string());
        let tcp = Tcp {
            mtu: self.mtu,
            rx_buffer: size(self.rx_buffer.unwrap_or(self.buffer))?,
            tx_buffer: size(self.tx_buffer.unwrap_or(self.buffer))?,
            cc: self.cc,
            nagle: self.nagle,
            ack_delay_ms: self.ack_delay.0,
            checksums: self.checksums,
            queue: size(self.queue)?,
        };
        let requests = match self.requests {
            true => Some(Requests {
                size: size(self.request_size)?,
                response_size: size(self.response_size)?,
                interval_ms: self.request_interval.as_secs_f64() * 1000.0,
            }),
            false => None,
        };
        let mut specs = Vec::new();
        for _ in 0..self.repeat {
            for d in dirs {
                let spec = RunSpec {
                    run: rand_u64(),
                    carrier,
                    direction: *d,
                    connections: self.conns,
                    duration_s: self.duration.as_secs_f64(),
                    amount: self.amount,
                    verify: self.verify,
                    tcp: tcp.clone(),
                    requests,
                    router: (carrier == Carrier::Router).then(|| spec::RouterSpec {
                        sets: self.sets.clone(),
                        mtu: None,
                    }),
                };
                spec.check()?;
                specs.push(spec);
            }
        }
        Ok(specs)
    }
}

/// A delayed ACK timeout in milliseconds, or none.
#[derive(Debug, Clone, Copy)]
struct AckDelay(Option<u64>);

fn parse_ack_delay(s: &str) -> Result<AckDelay, String> {
    spec::parse_ack_delay(s).map(AckDelay)
}

/// A random run ID (from the standard library's randomly keyed hasher).
pub(crate) fn rand_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    h.finish()
}

/// Resolves on SIGINT or SIGTERM.
pub(crate) async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    if let Ok(mut term) = signal(SignalKind::terminate()) {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    } else {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let threads = match (&cli.cmd, cli.threads) {
        (_, Some(t)) => t.max(1),
        (Cmd::Sim(args), None) => match args.load() {
            Ok((sc, _)) => sc.run.threads,
            Err(e) => {
                eprintln!("Error: {e:#}");
                return ExitCode::FAILURE;
            }
        },
        (_, None) => 1,
    };
    let _ = report::THREADS.set(threads);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .enable_all()
        .build();
    match rt {
        Ok(rt) => rt.block_on(start(cli)),
        Err(e) => {
            eprintln!("Error: starting the runtime: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn start(cli: Cli) -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    match run(cli.cmd).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(3),
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Runs a command; `Ok(false)` if a run did not complete.
async fn run(cmd: Cmd) -> anyhow::Result<bool> {
    match cmd {
        Cmd::Local { run, delay, pipe } => {
            if run.requests {
                anyhow::bail!("--requests needs `listen` and `dial`");
            }
            if !run.sets.is_empty() {
                anyhow::bail!("--set needs `listen` and `dial` (the router carrier)");
            }
            let mut all_ok = true;
            for spec in run.specs(Carrier::Pipe).map_err(anyhow::Error::msg)? {
                let pipe = usize::try_from(pipe)?;
                let r = local::run(spec.clone(), delay, pipe).await;
                let ctx = report::Context {
                    mode: "local",
                    label: run.label.clone(),
                    extra: vec![
                        ("delay_ms", json!(delay.as_secs_f64() * 1000.0)),
                        ("pipe", json!(pipe)),
                    ],
                };
                let v = report::report(
                    &spec,
                    &ctx,
                    &r.dialer,
                    &r.listener,
                    json!({"process": r.cpu}),
                );
                all_ok &= v["complete"] == json!(true);
                println!("{v}");
                eprintln!("{}", report::human(&v));
            }
            Ok(all_ok)
        }
        Cmd::Listen {
            node,
            duration,
            record_file,
            runs,
            accept_from,
            kernel_agent,
        } => {
            node::listen(
                &node,
                duration,
                record_file,
                runs,
                accept_from,
                kernel_agent,
            )
            .await
        }
        Cmd::Keygen { out } => {
            println!("{}", node::keygen(&out)?);
            Ok(true)
        }
        Cmd::Dial { dial, carrier, run } => {
            if carrier.contains(&Carrier::Pipe) {
                anyhow::bail!("the pipe carrier is for `local` only");
            }
            if !run.sets.is_empty() && !carrier.contains(&Carrier::Router) {
                anyhow::bail!("--set applies to the router carrier only");
            }
            let mut specs = Vec::new();
            for c in carrier {
                for s in run.specs(c).map_err(anyhow::Error::msg)? {
                    specs.push((s, run.label.clone()));
                }
            }
            node::dial(&dial, specs).await
        }
        Cmd::Sim(args) => sim::run(&args).await,
        Cmd::MemHost(args) => mem::host::run(&args).await,
        Cmd::MemRun(args) => mem::run::run(&args).await,
        Cmd::MemCheck => {
            let check = mem::probe::allocator_check().ok_or_else(|| {
                anyhow::anyhow!("this build has no counting allocator (feature alloc-count)")
            })?;
            println!("{check}");
            Ok(check["ok"] == json!(true))
        }
        #[cfg(all(feature = "kernel", target_os = "linux"))]
        Cmd::KernelAgent(args) => {
            kernel::run_agent(&args).await?;
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn command_line() {
        Cli::command().debug_assert();
        let cli = Cli::try_parse_from([
            "smoltcp-experiments",
            "dial",
            "--peer-record",
            "00",
            "--carrier",
            "raw",
            "--direction",
            "both",
            "--ack-delay",
            "off",
            "--nagle",
            "off",
            "--buffer",
            "4MiB",
            "--repeat",
            "2",
        ])
        .unwrap();
        let Cmd::Dial { carrier, run, .. } = cli.cmd else {
            panic!("dial expected");
        };
        let specs = run.specs(carrier[0]).unwrap();
        assert_eq!(specs.len(), 4);
        assert_eq!(specs[1].direction, Direction::Download);
        let t = &specs[0].tcp;
        assert_eq!(
            (t.ack_delay_ms, t.nagle, t.rx_buffer),
            (None, false, 4 << 20)
        );
    }

    #[test]
    fn listener_runs_and_keyed_dialer() {
        let id = "0x00000000000000000000000000000000000000aa";
        let relay = "https://relay.example:443,quic=7842";
        let cli = Cli::try_parse_from([
            "smoltcp-experiments",
            "listen",
            "--relay",
            relay,
            "--relay-only",
            "--runs",
            "2",
            "--accept-from",
            id,
        ])
        .unwrap();
        let Cmd::Listen {
            runs, accept_from, ..
        } = cli.cmd
        else {
            panic!("listen expected");
        };
        assert_eq!(runs, Some(2));
        assert_eq!(accept_from.map(|a| a.to_string()), Some(id.to_string()));
        // Relays only, but no relay: refused.
        assert!(Cli::try_parse_from(["smoltcp-experiments", "listen", "--relay-only"]).is_err());
        let cli = Cli::try_parse_from([
            "smoltcp-experiments",
            "dial",
            "--peer-record",
            "00",
            "--key",
            "dialer.key",
            "--relay-amount",
            "64MiB",
            "--carrier",
            "raw,stream",
            "--quic-stream-window",
            "32MiB",
        ])
        .unwrap();
        let Cmd::Dial { dial, carrier, .. } = cli.cmd else {
            panic!("dial expected");
        };
        assert_eq!(dial.relay_amount, Some(64 << 20));
        assert_eq!(carrier, [Carrier::Raw, Carrier::Stream]);
        assert!(Cli::try_parse_from(["smoltcp-experiments", "listen", "--runs", "0"]).is_err());
        assert!(Cli::try_parse_from(["smoltcp-experiments", "keygen", "--out", "k"]).is_ok());
    }
}
