//! `mem-host`: the providers of `mem-run`, many endpoints in one process.
//! Each endpoint serves one run at a time: the plan (its node of the
//! workload's scenario), the start, the stop with its result.

use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicU64},
    time::Instant,
};

use anyhow::{Context as _, bail, ensure};
use clap::Args;
use golem_p2p::{Connection, Endpoint, NodeId};
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, oneshot, watch},
    task::JoinHandle,
};

use super::{FromHost, Quic, TAG_MEM, ToHost};
use crate::{
    carrier::{DatagramOptions, NodeShared, datagram_margin},
    router::{self, Meter, NodeOutcome, NodePlan},
    scenario::TcpStack,
};

#[derive(Args, Debug, Clone)]
pub struct HostArgs {
    /// Provider endpoints in this process (each with its own node ID and
    /// UDP socket).
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=1000))]
    pub endpoints: u32,
    /// The IP address to bind every endpoint to (each on a free port),
    /// e.g. `127.0.0.1`.
    #[arg(long)]
    pub bind: Option<std::net::IpAddr>,
    /// The Unix socket of a kernel agent: a plan whose provider runs the
    /// kernel's TCP (`node.1.tcp.stack = "kernel"`) gets its VM there, as
    /// `listen --kernel-agent`.
    #[arg(long, value_name = "SOCKET")]
    pub kernel_agent: Option<PathBuf>,
}

/// How long a provider waits at the stop for its own connections to
/// finish (it may still be acknowledging the requestor's last segments).
const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// A run of one endpoint.
enum State {
    Idle,
    Prepared(Box<Prepared>),
    Running(Box<Running>),
}

struct Prepared {
    node: usize,
    shared: Arc<NodeShared>,
    plan: NodePlan,
    slots: usize,
    kernel: Option<crate::kernel::Session>,
    conn: Connection,
    quic0: Quic,
}

struct Running {
    node: usize,
    shared: Arc<NodeShared>,
    mtu: usize,
    stop: watch::Sender<bool>,
    task: JoinHandle<NodeOutcome>,
    done: Option<oneshot::Receiver<()>>,
    conn: Connection,
    quic0: Quic,
    kernel: bool,
    /// This process's CPU from `Go` (with more providers in the process,
    /// theirs too).
    cpu: crate::report::CpuMeter,
}

struct Provider {
    ep: Endpoint,
    kernel_agent: Option<PathBuf>,
    state: Mutex<State>,
}

/// Runs the providers until SIGINT or SIGTERM.
pub async fn run(args: &HostArgs) -> anyhow::Result<bool> {
    let bind = args.bind.map(|ip| std::net::SocketAddr::new(ip, 0));
    let mut providers = Vec::new();
    for i in 0..args.endpoints as usize {
        let ep = super::bind(bind, None, &[]).await?;
        println!("{}", super::ready_line(i, &ep));
        providers.push(Arc::new(Provider {
            ep,
            kernel_agent: args.kernel_agent.clone(),
            state: Mutex::new(State::Idle),
        }));
    }
    for p in &providers {
        let p = p.clone();
        tokio::spawn(async move {
            while let Some(inc) = p.ep.accept().await {
                let p = p.clone();
                tokio::spawn(async move {
                    let from = inc.from();
                    if let Err(e) = serve(&p, inc).await {
                        tracing::warn!(%from, "mem-host: {e:#}");
                    }
                });
            }
        });
    }
    crate::shutdown_signal().await;
    for p in &providers {
        if let State::Running(r) = std::mem::replace(&mut *p.state.lock().await, State::Idle) {
            let _ = r.stop.send(true);
        }
        p.ep.close().await;
    }
    Ok(true)
}

async fn serve(p: &Provider, inc: golem_p2p::IncomingStream) -> anyhow::Result<()> {
    let from = inc.from();
    let conn = inc.connection().clone();
    let (mut send, mut recv) = inc.into_streams();
    let mut tag = [0u8; 1];
    tokio::time::timeout(super::STEP_TIMEOUT, recv.read_exact(&mut tag)).await??;
    ensure!(tag[0] == TAG_MEM, "unknown stream tag {}", tag[0]);
    let msg = super::read_msg(recv).await?;
    let answer = match step(p, from, &conn, msg).await {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!(%from, "mem-host: {e:#}");
            FromHost::Failed(format!("{e:#}"))
        }
    };
    super::answer(&mut send, &answer).await
}

async fn step(
    p: &Provider,
    from: NodeId,
    conn: &Connection,
    msg: ToHost,
) -> anyhow::Result<FromHost> {
    let mut state = p.state.lock().await;
    match msg {
        ToHost::Plan {
            workload,
            node,
            requestor,
            mtu,
            seed,
        } => {
            ensure!(
                matches!(*state, State::Idle),
                "busy: a run is prepared or running"
            );
            let requestor: NodeId = requestor.parse().context("the requestor's ID")?;
            ensure!(from == requestor, "the plan is not from its requestor");
            let sc = workload.scenario()?;
            ensure!(
                (1..sc.nodes.len()).contains(&node),
                "node {node} is not a provider"
            );
            let mut ids = vec![requestor; sc.nodes.len()];
            ids[node] = p.ep.node_id();
            let mtu = mtu.min(sc.max_mtu());
            // This endpoint has golem-p2p's QUIC defaults: a 1 MiB datagram
            // send buffer.
            let dgram = DatagramOptions {
                margin: datagram_margin(1 << 20),
                oversized: sc.carrier.oversized,
                read_rate: sc.carrier.read_rate()?,
                // The pacer (`carrier.pace`) paces the requestor's carrier
                // only: this one carries the VM's ACKs of the uploads and
                // its downloads, which the kernel's TCP paces itself.
                pace: None,
            };
            let shared = NodeShared::new(
                node,
                p.ep.clone(),
                ids,
                sc.carrier.kind,
                sc.carrier.limit()?,
                mtu,
                dgram,
            );
            shared.without_wait_samples();
            shared.start_datagram_readers();
            let (conns, mut per_node) = crate::sim::plan_seeded(&sc, Some(seed))?;
            let plan = NodePlan {
                addr: sc.nodes[node].addr.expect("filled in"),
                tcp: sc.tcp_of(node),
                mtu: sc.iface_mtu(node, mtu),
                conns: std::mem::take(&mut per_node[node]),
                verify: sc.run.verify,
                stall: sc.run.stall,
                seed: crate::rand_u64(),
                series: sc.run.series,
                sniffer: sc.run.sniffer,
                regions: Default::default(),
            };
            let kernel = if plan.tcp.stack == TcpStack::Kernel {
                let agent = p.kernel_agent.as_deref().context(
                    "node.1.tcp.stack = \"kernel\": this host has no kernel agent (--kernel-agent)",
                )?;
                let s = crate::kernel::Session::open_at(agent, node, &plan, sc.run.sample)
                    .await
                    .context("the kernel node's agent")?;
                Some(s)
            } else {
                None
            };
            let is_kernel = kernel.is_some();
            let iface = plan.mtu;
            *state = State::Prepared(Box::new(Prepared {
                node,
                shared,
                plan,
                slots: conns.len(),
                kernel,
                conn: conn.clone(),
                quic0: Quic::of(conn),
            }));
            Ok(FromHost::Ready {
                mtu: iface,
                kernel: is_kernel,
            })
        }
        ToHost::Go => {
            let State::Prepared(pr) = std::mem::replace(&mut *state, State::Idle) else {
                bail!("go without a plan");
            };
            let pr = *pr;
            let meter: Meter = Arc::new((0..pr.slots).map(|_| AtomicU64::new(0)).collect());
            let (stop_tx, stop_rx) = watch::channel(false);
            let (done_tx, done_rx) = oneshot::channel();
            let t0 = Instant::now();
            let cpu = crate::report::CpuMeter::start();
            let mtu = pr.plan.mtu;
            let kernel = pr.kernel.is_some();
            let task = match pr.kernel {
                Some(k) => tokio::spawn(crate::kernel::run_node(
                    k,
                    pr.shared.clone(),
                    pr.plan,
                    t0,
                    meter,
                    stop_rx,
                    done_tx,
                )),
                None => tokio::spawn(router::run(
                    pr.shared.clone(),
                    pr.plan,
                    t0,
                    meter,
                    stop_rx,
                    done_tx,
                )),
            };
            *state = State::Running(Box::new(Running {
                node: pr.node,
                shared: pr.shared,
                mtu,
                stop: stop_tx,
                task,
                done: Some(done_rx),
                conn: pr.conn,
                quic0: pr.quic0,
                kernel,
                cpu,
            }));
            Ok(FromHost::Started)
        }
        ToHost::Stop => {
            let r = match std::mem::replace(&mut *state, State::Idle) {
                State::Running(r) => r,
                State::Prepared(pr) => {
                    pr.shared.shutdown();
                    bail!("stopped before the start");
                }
                State::Idle => bail!("stop without a run"),
            };
            let mut r = *r;
            // The requestor is done; this end may still be acknowledging its
            // last segments.
            let late = match r.done.take() {
                Some(done) => tokio::time::timeout(STOP_WAIT, done).await.is_err(),
                None => false,
            };
            let _ = r.stop.send(true);
            let out = r.task.await.unwrap_or_else(|e| NodeOutcome {
                error: Some(format!("the stack failed: {e}")),
                ..NodeOutcome::default()
            });
            let links: Vec<Value> = r.shared.links().iter().map(|l| json!(l.stats())).collect();
            let read = super::datagrams_read(&r.shared);
            r.shared.shutdown();
            let quic = Quic::of(&r.conn).since(&r.quic0);
            Ok(FromHost::Result(json!({
                "node": r.node,
                "mtu": r.mtu,
                "kernel": r.kernel,
                "not_done_in_time": late,
                "outcome": out,
                "links": links,
                // Dropped by QUIC's datagram receive buffer (mem-run's
                // `datagram_receive_dropped`).
                "datagram_receive_dropped": quic.datagrams_in.saturating_sub(read),
                "cpu": r.cpu.read(),
                "quic": quic,
            })))
        }
    }
}
