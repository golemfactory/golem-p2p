//! The `router` carrier of `listen` and `dial`: the stacks and carriers of
//! `sim` (`router.rs`, `carrier.rs`) on the golem-p2p connection between
//! the two processes, set with `sim`'s scenario keys (`--set`).
//!
//! The run is the scenario of a pair: node 0 is the dialer, node 1 the
//! listener, and one bulk transfer of `--conns` TCP connections whose
//! client is the dialer, in the run's direction. The scenario's `[tcp]`
//! and `[carrier]` settings apply as in `sim` (smoltcp 0.14 or 0.8.1 per
//! node, a poll tick, buffer budgets, the stream, stream-drop and datagram
//! carriers); the QUIC settings are the processes' own (`--quic-*` of
//! `listen` and `dial`), as are the runtime's threads (`--threads`), so
//! `quic.*`, `node.N.quic`, `network.*`, `transfer.*` and `run.threads`
//! are refused.
//!
//! Each end starts its stack on its own clock: the listener before it
//! accepts the run (its sockets listen from the start), the dialer when it
//! is accepted (its clients connect at once). Each end reports its
//! connections with the bytes its application received in every second of
//! the run (`per_second`).
//!
//! The listener's node may be Linux's TCP instead of smoltcp
//! (`node.1.tcp.stack = "kernel"`): a kernel node as in `sim` (`kernel/`),
//! whose agent the listener names with `--kernel-agent`. Its device may be
//! a TAP device, a VM's interface. Both ends draw the kernel's client ports
//! from the run's ID, so that they agree on them.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, ensure};
use golem_p2p::{Connection, Endpoint, NodeId};
use golem_p2p_sim::stats::QuicStats;
use serde_json::{Value, json};
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
};

use crate::{
    carrier::{DatagramOptions, NodeShared, datagram_margin},
    report::{ConnSide, SideResult},
    router::{self, Meter, NodeOutcome, NodePlan},
    scenario::{self, MtuPolicy, Oversized, Scenario, TcpStack},
    spec::{Direction, RunSpec},
};

/// Time the run's transfer may take beyond its end before the stack is
/// stopped (`run.grace`; a setting may change it).
const GRACE: &str = "10s";

/// The scenario of a run.
pub fn scenario(spec: &RunSpec) -> anyhow::Result<Scenario> {
    let r = spec.router.as_ref().context("no router settings")?;
    for s in &r.sets {
        let key = s.split_once('=').map_or(s.as_str(), |(k, _)| k).trim();
        let parts: Vec<&str> = key.split('.').collect();
        let refused = matches!(parts[0], "quic" | "network" | "transfer" | "node")
            && !(parts[0] == "node" && parts.get(2).is_some_and(|p| p.starts_with("tcp")))
            || key == "run.threads";
        ensure!(
            !refused,
            "--set {key}: the router carrier takes [tcp], [carrier], [run] and \
             node.N.tcp settings only"
        );
    }
    let direction = match spec.direction {
        Direction::Upload => "upload",
        Direction::Download => "download",
    };
    let amount = spec
        .amount
        .map_or(String::new(), |a| format!("amount = {a}\n"));
    let text = format!(
        "[network]\n\
         topology = \"pair\"\n\
         [run]\n\
         grace = \"{GRACE}\"\n\
         verify = {verify}\n\
         [[node]]\n\
         name = \"dialer\"\n\
         [[node]]\n\
         name = \"listener\"\n\
         [[transfer]]\n\
         client = \"dialer\"\n\
         server = \"listener\"\n\
         direction = \"{direction}\"\n\
         connections = {conns}\n\
         duration = \"{ms}ms\"\n\
         {amount}",
        verify = spec.verify,
        conns = spec.connections,
        ms = (spec.duration_s * 1000.0).round() as u64,
    );
    let sc = scenario::parse(&text, &r.sets)?;
    ensure!(
        sc.tcp_of(0).stack != TcpStack::Kernel,
        "the router carrier's dialer runs smoltcp only (the listener may run the kernel's TCP)"
    );
    Ok(sc)
}

/// The IP MTU the datagram carrier allows on `conn`, as `sim` takes it
/// (`run_bound`): the largest datagram at QUIC's initial path MTU, or at
/// the path MTU now (`carrier.mtu = "path"`), less one byte; and the facts
/// it came from.
pub(crate) fn datagram_floor(sc: &Scenario, conn: &Connection) -> anyhow::Result<(usize, Value)> {
    let ic = conn.iroh_connection();
    let max = ic
        .max_datagram_size()
        .context("the peer does not accept datagrams")?;
    let path_mtu = usize::from(QuicStats::of(ic).mtu);
    // The processes' QUIC settings: the initial MTU is QUIC's 1200 bytes.
    let min = 1200;
    let floor = match sc.carrier.mtu {
        MtuPolicy::Initial => max.saturating_sub(path_mtu.saturating_sub(min)),
        MtuPolicy::Path => max,
    }
    .saturating_sub(1);
    let info = json!({
        "policy": sc.carrier.mtu,
        "max_datagram_size": max,
        "path_mtu": path_mtu,
        "floor": floor,
    });
    Ok((floor, info))
}

/// One end of a run, ready to start: its carriers accept and read the
/// peer's packets already (they wait in the carrier's queue until the
/// stack starts).
pub struct Prepared {
    sc: Scenario,
    me: usize,
    shared: Arc<NodeShared>,
    plan: NodePlan,
    slots: usize,
    datagram: Option<Value>,
    /// A kernel node: its agent's session (`open_kernel`).
    kernel: Option<crate::kernel::Session>,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        self.shared.shutdown();
    }
}

impl Prepared {
    /// End `me` (0: the dialer, 1: the listener) of `spec` on `conn`.
    /// `ids`: the dialer's and the listener's node IDs. `accept`: the
    /// carriers take the endpoint's incoming streams (the dialer; the
    /// listener's streams come through `NodeShared` from its own accept
    /// loop).
    pub fn new(
        spec: &RunSpec,
        me: usize,
        ep: &Endpoint,
        conn: &Connection,
        ids: [NodeId; 2],
        accept: bool,
    ) -> anyhow::Result<Self> {
        let sc = scenario(spec)?;
        let datagram = sc.carrier.kind.is_datagram();
        // The carrier's MTU: the larger interface of the two ends, at most
        // the dialer's choice and the largest datagram. Each end's own
        // interface is its `tcp.mtu` within it: a node may set its own (a
        // VM whose runtime sets its interface), and the MSS each end
        // advertises keeps the other's segments within it.
        let mut mtu = sc.max_mtu();
        if let Some(m) = spec.router.as_ref().and_then(|r| r.mtu) {
            mtu = mtu.min(m);
        }
        let mut info = None;
        if datagram {
            let (floor, i) = datagram_floor(&sc, conn)?;
            mtu = mtu.min(floor);
            info = Some(i);
        }
        let dgram = DatagramOptions {
            margin: datagram_margin(1 << 20),
            oversized: sc.carrier.oversized,
            read_rate: sc.carrier.read_rate()?,
            pace: sc.carrier.pace()?,
        };
        let shared = NodeShared::new(
            me,
            ep.clone(),
            ids.to_vec(),
            sc.carrier.kind,
            sc.carrier.limit()?,
            mtu,
            dgram,
        );
        if datagram {
            shared.start_datagram_readers();
        }
        if accept && (!datagram || sc.carrier.oversized == Oversized::Stream) {
            shared.start_accepting();
        }
        let (conns, mut per_node) = crate::sim::plan_seeded(&sc, Some(spec.run))?;
        let plan = NodePlan {
            addr: sc.nodes[me].addr.expect("filled in"),
            tcp: sc.tcp_of(me),
            mtu: sc.iface_mtu(me, mtu),
            conns: std::mem::take(&mut per_node[me]),
            verify: sc.run.verify,
            stall: sc.run.stall,
            seed: crate::rand_u64(),
            series: sc.run.series,
            sniffer: sc.run.sniffer,
            regions: Default::default(),
        };
        Ok(Self {
            sc,
            me,
            shared,
            plan,
            slots: conns.len(),
            datagram: info,
            kernel: None,
        })
    }

    /// Whether this end is a kernel node.
    pub fn is_kernel(&self) -> bool {
        self.plan.tcp.stack == TcpStack::Kernel
    }

    /// A kernel node: hands the plan to the agent at `agent`, which opens
    /// the device and listens (before the run is accepted, as a smoltcp
    /// node listens from `new`).
    pub async fn open_kernel(&mut self, agent: Option<&std::path::Path>) -> anyhow::Result<()> {
        if !self.is_kernel() {
            return Ok(());
        }
        let agent = agent.context(
            "node.1.tcp.stack = \"kernel\": this listener has no kernel agent (--kernel-agent)",
        )?;
        let session =
            crate::kernel::Session::open_at(agent, self.me, &self.plan, self.sc.run.sample)
                .await
                .context("the kernel node's agent")?;
        self.kernel = Some(session);
        Ok(())
    }

    /// The carrier's MTU, the largest IP packet of either end; the
    /// listener takes it as the dialer's choice.
    pub fn mtu(&self) -> usize {
        self.shared.mtu
    }

    /// The carriers, for the listener's accept loop.
    pub fn shared(&self) -> Arc<NodeShared> {
        self.shared.clone()
    }

    /// Starts the stack (a kernel node: the pump, and the agent's
    /// workload); the run's clock starts now.
    pub fn start(mut self) -> Running {
        let meter: Meter = Arc::new((0..self.slots).map(|_| AtomicU64::new(0)).collect());
        let (stop_tx, stop_rx) = watch::channel(false);
        let (done_tx, done_rx) = oneshot::channel();
        let t0 = Instant::now();
        let task = match self.kernel.take() {
            Some(k) => tokio::spawn(crate::kernel::run_node(
                k,
                self.shared.clone(),
                self.plan.clone(),
                t0,
                meter.clone(),
                stop_rx.clone(),
                done_tx,
            )),
            None => tokio::spawn(router::run(
                self.shared.clone(),
                self.plan.clone(),
                t0,
                meter.clone(),
                stop_rx.clone(),
                done_tx,
            )),
        };
        let sampler = tokio::spawn(per_second(meter, t0, stop_rx));
        Running {
            p: self,
            t0,
            stop_tx,
            task,
            done: Some(done_rx),
            sampler,
        }
    }
}

/// A running end.
pub struct Running {
    p: Prepared,
    t0: Instant,
    stop_tx: watch::Sender<bool>,
    task: JoinHandle<NodeOutcome>,
    done: Option<oneshot::Receiver<()>>,
    sampler: JoinHandle<Vec<Vec<u64>>>,
}

impl Running {
    /// Waits until this end's connections finished their part (the stack
    /// keeps acknowledging the peer's segments), or the transfer's end plus
    /// `run.grace`; the error if not in time.
    pub async fn wait_done(&mut self) -> Option<String> {
        let deadline = self.t0 + self.p.sc.end() + self.p.sc.run.grace;
        let done = self.done.take()?;
        match tokio::time::timeout_at(deadline.into(), done).await {
            Ok(Ok(())) => None,
            Ok(Err(_)) => Some("the stack ended early".into()),
            Err(_) => Some("run did not complete in time".into()),
        }
    }

    /// Stops the stack and the carriers: this end's result.
    pub async fn stop(self) -> SideResult {
        let _ = self.stop_tx.send(true);
        let out = self.task.await.unwrap_or_else(|e| NodeOutcome {
            error: Some(format!("the stack failed: {e}")),
            ..NodeOutcome::default()
        });
        let seconds = self.sampler.await.unwrap_or_default();
        let p = &self.p;
        let conns = out
            .conns
            .iter()
            .map(|c| {
                let per_second = match c.sends {
                    false => seconds.get(c.slot).cloned().unwrap_or_default(),
                    true => Vec::new(),
                };
                // The cumulative bytes at the end of each second, for the
                // steady rate.
                let mut sum = 0;
                let progress = per_second
                    .iter()
                    .enumerate()
                    .map(|(i, b)| {
                        sum += b;
                        ((i + 1) as f64, sum)
                    })
                    .collect();
                ConnSide {
                    index: c.index,
                    bytes: c.bytes,
                    first_s: c.first_s,
                    last_s: c.last_s,
                    done: c.done,
                    error: c.error.clone(),
                    tcp: c.tcp.clone(),
                    progress,
                    established_s: c.established_s,
                    stall_max_ms: (!c.sends).then_some(c.stall_max_ms),
                    per_second,
                    kernel: c.kernel.clone(),
                }
            })
            .collect();
        let links: Vec<Value> = p.shared.links().iter().map(|l| json!(l.stats())).collect();
        let mut node = serde_json::to_value(NodeOutcome {
            conns: Vec::new(),
            ..out.clone()
        })
        .unwrap_or_default();
        node["node"] = json!(p.me);
        node["mtu"] = json!(p.plan.mtu);
        node["tcp"] = json!(p.plan.tcp);
        node["carrier"] = json!(p.sc.carrier);
        node["datagram"] = p.datagram.clone().unwrap_or(Value::Null);
        node["links"] = json!(links);
        node.as_object_mut().map(|o| o.remove("conns"));
        SideResult {
            conns,
            error: out.error.clone(),
            router: Some(node),
            ..SideResult::default()
        }
    }
}

/// The bytes each connection's application received in every second from
/// `t0`, until `stop`; the last entry is the part of a second before it.
async fn per_second(meter: Meter, t0: Instant, mut stop: watch::Receiver<bool>) -> Vec<Vec<u64>> {
    let read = |m: &Meter| -> Vec<u64> { m.iter().map(|a| a.load(Ordering::Relaxed)).collect() };
    let mut out = vec![Vec::new(); meter.len()];
    let mut last = vec![0u64; meter.len()];
    let second = Duration::from_secs(1);
    let mut tick = tokio::time::interval_at((t0 + second).into(), second);
    loop {
        let stopping = tokio::select! {
            _ = tick.tick() => false,
            _ = stop.changed() => true,
        };
        let now = read(&meter);
        for (i, v) in now.iter().enumerate() {
            if !stopping || *v > last[i] {
                out[i].push(v - last[i]);
            }
            last[i] = *v;
        }
        if stopping || *stop.borrow() {
            return out;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{Carrier, RouterSpec, Tcp};

    fn spec(sets: &[&str]) -> RunSpec {
        RunSpec {
            run: 1,
            carrier: Carrier::Router,
            direction: Direction::Download,
            connections: 5,
            duration_s: 30.0,
            amount: None,
            verify: false,
            tcp: Tcp {
                mtu: 1500,
                rx_buffer: 1 << 20,
                tx_buffer: 1 << 20,
                cc: crate::spec::Cc::None,
                nagle: true,
                ack_delay_ms: None,
                checksums: true,
                queue: 1 << 18,
            },
            requests: None,
            router: Some(RouterSpec {
                sets: sets.iter().map(|s| s.to_string()).collect(),
                mtu: None,
            }),
        }
    }

    /// The VPN as yagna's golem-p2p branch ships it, with a VM beside it.
    #[test]
    fn scenario_of_a_run() {
        let sc = scenario(&spec(&[
            "carrier.kind=\"stream-drop\"",
            "tcp.stack=0.8.1",
            "tcp.cc=none",
            "tcp.mtu=1386",
            "tcp.poll-tick=250ms",
            "tcp.buffers=\"shared-send\"",
            "tcp.budget=512KiB",
            "tcp.rx-buffer=4MiB",
            "node.1.tcp.stack=0.14",
            "node.1.tcp.cc=cubic",
            "node.1.tcp.poll-tick=off",
            "node.1.tcp.buffers=own",
        ]))
        .unwrap();
        assert_eq!(sc.nodes.len(), 2);
        let t = &sc.transfers[0];
        assert_eq!((t.connections, t.direction), (5, scenario::Dir::Download));
        assert_eq!(t.duration, Duration::from_secs(30));
        assert_eq!(sc.tcp_of(0).stack, TcpStack::V081);
        assert_eq!(sc.tcp_of(0).socket_buffers(5), (4 << 20, 512 << 10));
        assert_eq!(sc.tcp_of(1).stack, TcpStack::V014);
        assert_eq!(sc.tcp_of(1).poll_tick().unwrap(), None);
        let (conns, per_node) = crate::sim::plan(&sc).unwrap();
        assert_eq!(conns.len(), 5);
        assert!(per_node[0].iter().all(|c| c.client));
        assert!(per_node[1].iter().all(|c| !c.client));
    }

    /// The listener may run the kernel's TCP (a VM behind a TAP device), the
    /// dialer may not; both ends draw the same client ports from the run's
    /// ID.
    #[test]
    fn kernel_listener() {
        let vm = ["node.1.tcp.stack=\"kernel\"", "node.1.tcp.mtu=1220"];
        assert!(scenario(&spec(&["node.0.tcp.stack=\"kernel\""])).is_err());
        let sc = scenario(&spec(&vm));
        if !crate::kernel::AVAILABLE {
            assert!(sc.is_err(), "a build without the kernel feature refuses it");
            return;
        }
        let sc = sc.unwrap();
        assert_eq!(sc.tcp_of(1).stack, TcpStack::Kernel);
        let ports = |seed| {
            let (_, per_node) = crate::sim::plan_seeded(&sc, Some(seed)).unwrap();
            per_node[0].iter().map(|c| c.local_port).collect::<Vec<_>>()
        };
        assert_eq!(ports(7), ports(7));
        assert_ne!(ports(7), ports(8));
        let (_, per_node) = crate::sim::plan_seeded(&sc, Some(7)).unwrap();
        let (dialer, listener) = (&per_node[0], &per_node[1]);
        for (c, l) in dialer.iter().zip(listener) {
            assert_eq!((c.local_port, c.remote_port), (l.remote_port, l.local_port));
        }
    }

    #[test]
    fn refuses_what_the_processes_set() {
        for s in ["quic.cc=bbr", "node.1.quic.cc=bbr", "network.delay=1ms"] {
            assert!(scenario(&spec(&[s])).is_err(), "{s}");
        }
        assert!(scenario(&spec(&["run.threads=4"])).is_err());
        assert!(scenario(&spec(&["transfer.0.connections=2"])).is_err());
        assert!(scenario(&spec(&["run.stall=1s"])).is_ok());
    }
}
