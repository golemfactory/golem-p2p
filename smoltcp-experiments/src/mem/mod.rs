//! Memory per connection: how little a requestor's connections to providers
//! can hold, and what that costs in throughput (docs/memory-tuning.md).
//!
//! Two commands, one process each side:
//!
//! * `mem-host` holds the providers: `--endpoints K` golem-p2p endpoints
//!   in one process, each a provider with its own node ID and UDP socket,
//!   and prints one `ready` line per endpoint. Each provider's VM is a
//!   smoltcp stand-in in that process, or (node 1 only) Linux's TCP behind
//!   a TAP device, through a kernel agent (`--kernel-agent`, as `listen`).
//! * `mem-run` is the requestor: one endpoint and one smoltcp interface
//!   (node 0 of the run's scenario) with a direct QUIC connection to each
//!   of `--peers N` providers. It runs the workload in phases and reads
//!   its own process at every step and phase (`probe`): the live heap and
//!   its peak (the counting allocator, feature `alloc-count`), the
//!   resident set, CPU, threads, tasks and descriptors. One JSON line per
//!   run.
//!
//! The run is a `sim` scenario (`scenario.rs`) that both ends build from
//! the same [`Workload`]: node 0 the requestor, node `i` provider `i`; one
//! TCP connection per provider for requests ("rr", from the start, idle
//! until its first request), and bulk transfers on some providers. The
//! requestor's settings are the scenario's (`--set`, as `sim` takes
//! them): `[tcp]` and `[carrier]` for its stack and carriers, `[quic]` for
//! its endpoint; the providers' endpoints keep golem-p2p's defaults, and
//! their VMs the stand-in's settings (`node.N.tcp`) unless a `--set` says
//! otherwise. The packets go as QUIC datagrams (the datagram carrier,
//! `carrier.rs`) on the one connection of each pair.
//!
//! Control: the requestor opens a new stream for each step (as a GSB call
//! does), starting with [`TAG_MEM`], and writes one JSON line
//! ([`ToHost`]); the provider answers with one ([`FromHost`]): the plan
//! (`Ready` once its carrier reads and its sockets listen), the start of
//! the clock (`Go`), and the end (`Stop`, answered with the provider's
//! result). No stream stays open between steps.

pub mod host;
pub mod probe;
pub mod run;

use std::{fmt::Write as _, net::SocketAddr, time::Duration};

use anyhow::{Context as _, bail, ensure};
use golem_p2p::{
    Connection, Endpoint, Identities, InMemorySigner, MemoryDiscovery, MultiDiscovery, NodeId,
    TransportMode, TransportTuning, VerifiedRecord,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

use crate::scenario::{self, Oversized, Scenario, TcpStack};

/// First byte of a control stream.
pub const TAG_MEM: u8 = b'M';

/// Longest control message (a plan of 300 providers is a few KiB).
const MAX_LINE: u64 = 1 << 20;

/// How long one control step may take.
pub const STEP_TIMEOUT: Duration = Duration::from_secs(60);

/// How long the stacks may take beyond the workload's end to finish
/// (`run.grace`).
pub const GRACE: Duration = Duration::from_secs(60);

/// The stand-in for a provider's VM, as `node.N.tcp` settings: smoltcp
/// 0.14 with Cubic, Nagle off, delayed ACK 40 ms, its own timers, buffers
/// of `buffer` each way, and the IP MTU that ya-runtime-vm gives a VM's
/// VPN interface (1220), as ya-relay-measure's stand-in.
pub fn standin(buffer: u64) -> String {
    format!(
        "{{ stack = \"0.14\", cc = \"cubic\", buffers = \"own\", buffer = {buffer}, \
         rx-buffer = {buffer}, tx-buffer = {buffer}, nagle = false, ack-delay = \"40ms\", \
         poll-tick = \"off\", sack-recovery = false, mtu = 1220 }}"
    )
}

/// A bulk transfer of the workload: on provider `peer` (1-based), from
/// `start_ms` for `duration_ms`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Bulk {
    pub peer: usize,
    /// The provider sends (else the requestor).
    pub download: bool,
    pub start_ms: u64,
    pub duration_ms: u64,
}

/// What both ends build the run's scenario from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Workload {
    /// Providers (nodes 1 to `peers`).
    pub peers: usize,
    /// Settings over the scenario, as `sim --set` takes them.
    pub sets: Vec<String>,
    /// The providers' VMs: their `node.N.tcp` table (inline TOML).
    pub standin: String,
    /// Requests on every provider's rr connection: the first at
    /// `first_request_ms`, then every `every_ms`, until `end_ms`.
    pub first_request_ms: u64,
    pub every_ms: u64,
    pub request: usize,
    pub response: usize,
    pub end_ms: u64,
    pub bulk: Vec<Bulk>,
}

impl Workload {
    /// The scenario's text, before `sets`.
    fn text(&self) -> String {
        let mut t = String::new();
        let _ = write!(
            t,
            "[network]\ntopology = \"pair\"\n\
             [run]\ngrace = \"{}s\"\nsniffer = false\nseries = false\n\
             [[node]]\nname = \"requestor\"\n",
            GRACE.as_secs()
        );
        for i in 1..=self.peers {
            let _ = write!(t, "[[node]]\nname = \"p{i}\"\ntcp = {}\n", self.standin);
        }
        for i in 1..=self.peers {
            let _ = write!(
                t,
                "[[transfer]]\nname = \"rr-{i}\"\nclient = \"requestor\"\nserver = \"p{i}\"\n\
                 kind = \"requests\"\nevery = \"{}ms\"\nrequest = {}\nresponse = {}\n\
                 start = \"0ms\"\nduration = \"{}ms\"\n",
                self.every_ms, self.request, self.response, self.end_ms
            );
        }
        for (k, b) in self.bulk.iter().enumerate() {
            let _ = write!(
                t,
                "[[transfer]]\nname = \"bulk-{k}\"\nclient = \"requestor\"\nserver = \"p{}\"\n\
                 kind = \"bulk\"\ndirection = \"{}\"\nstart = \"{}ms\"\nduration = \"{}ms\"\n",
                b.peer,
                if b.download { "download" } else { "upload" },
                b.start_ms,
                b.duration_ms
            );
        }
        t
    }

    /// The run's scenario, checked for what this command runs.
    pub fn scenario(&self) -> anyhow::Result<Scenario> {
        ensure!(self.peers >= 1, "at least one provider");
        ensure!(
            self.every_ms > 0 && self.first_request_ms < self.end_ms,
            "the requests: every above 0, the first before the end"
        );
        for b in &self.bulk {
            ensure!(
                (1..=self.peers).contains(&b.peer),
                "bulk transfer on provider {} of {}",
                b.peer,
                self.peers
            );
            ensure!(
                b.start_ms + b.duration_ms <= self.end_ms,
                "a bulk transfer ends after the requests"
            );
        }
        let sc = scenario::parse(&self.text(), &self.sets)?;
        ensure!(
            sc.carrier.kind.is_datagram() && sc.carrier.oversized == Oversized::Drop,
            "the requestor's connections carry the packets as QUIC datagrams \
             (carrier.kind = \"datagram\" or \"datagram-drop\", carrier.oversized = \"drop\")"
        );
        ensure!(
            sc.tcp_of(0).stack != TcpStack::Kernel,
            "the requestor (node 0) runs smoltcp"
        );
        for i in 2..sc.nodes.len() {
            ensure!(
                sc.tcp_of(i).stack != TcpStack::Kernel,
                "only provider 1 (node 1) may run the kernel's TCP (one VM device)"
            );
        }
        Ok(sc)
    }
}

/// The requestor's messages.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToHost {
    /// Prepare node `node` of the workload's scenario: its carrier reads
    /// the requestor's datagrams, its sockets (or its kernel agent's)
    /// listen. `mtu`: the carriers' largest packet (the requestor's
    /// choice). `seed`: the plan's (client ports of a kernel node).
    Plan {
        workload: Workload,
        node: usize,
        requestor: String,
        mtu: usize,
        seed: u64,
    },
    /// The run's clock starts.
    Go,
    /// The requestor is done: stop and report.
    Stop,
}

/// The provider's answers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromHost {
    Ready { mtu: usize, kernel: bool },
    Started,
    Result(Value),
    Failed(String),
}

/// Binds an endpoint with a new identity, direct UDP only (no relay, no
/// directory), the given records known.
pub async fn bind(
    addr: Option<SocketAddr>,
    tuning: Option<TransportTuning>,
    records: &[VerifiedRecord],
) -> anyhow::Result<Endpoint> {
    let signer = InMemorySigner::new();
    let id = signer.generate();
    let memory = MemoryDiscovery::new();
    for r in records {
        memory.store().insert(r);
    }
    let mut b = Endpoint::builder(signer, Identities::new(id))
        .discovery(MultiDiscovery::new().with(memory))
        .transport_mode(TransportMode::DirectOnly)
        // A provider's record must stay valid for the whole job.
        .record_ttl(Duration::from_secs(12 * 3600));
    if let Some(a) = addr {
        b = b.bind_addr(a);
    }
    if let Some(t) = tuning {
        b = b.transport_tuning(t);
    }
    Ok(b.bind().await?)
}

/// The `ready` line of a provider endpoint.
pub fn ready_line(index: usize, ep: &Endpoint) -> String {
    json!({
        "event": "ready",
        "index": index,
        "node_id": ep.node_id().to_string(),
        "record": hex::encode(ep.local_record().to_bytes()),
    })
    .to_string()
}

async fn read_line<R: tokio::io::AsyncRead + Unpin>(r: R) -> anyhow::Result<Vec<u8>> {
    let mut line = Vec::new();
    BufReader::new(r)
        .take(MAX_LINE)
        .read_until(b'\n', &mut line)
        .await?;
    if line.last() != Some(&b'\n') {
        bail!("the control stream ended early");
    }
    Ok(line)
}

/// One control step: a new stream to `to`, `msg`, and the answer.
pub async fn exchange(
    conn: &Connection,
    from: NodeId,
    to: NodeId,
    msg: &ToHost,
) -> anyhow::Result<FromHost> {
    let step = async {
        let (mut send, recv) = conn.open_bi(from, to).await?;
        let mut line = vec![TAG_MEM];
        serde_json::to_writer(&mut line, msg)?;
        line.push(b'\n');
        send.write_all(&line).await?;
        send.finish()?;
        let answer = read_line(recv).await?;
        Ok::<_, anyhow::Error>(serde_json::from_slice(&answer)?)
    };
    tokio::time::timeout(STEP_TIMEOUT, step)
        .await
        .context("no answer in time")?
}

/// Reads a control message (after its tag).
pub async fn read_msg(recv: golem_p2p::RecvStream) -> anyhow::Result<ToHost> {
    let line = tokio::time::timeout(STEP_TIMEOUT, read_line(recv))
        .await
        .context("no message in time")??;
    Ok(serde_json::from_slice(&line)?)
}

/// Answers on a control stream and finishes it.
pub async fn answer(send: &mut golem_p2p::SendStream, msg: &FromHost) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(msg)?;
    line.push(b'\n');
    send.write_all(&line).await?;
    send.finish()?;
    Ok(())
}

/// QUIC counters of a connection (totals since it opened) and its path
/// now.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct Quic {
    pub sent_packets: u64,
    pub lost_packets: u64,
    pub lost_bytes: u64,
    pub congestion_events: u64,
    pub datagrams_out: u64,
    pub datagrams_in: u64,
    pub udp_tx_bytes: u64,
    pub udp_rx_bytes: u64,
    /// The selected path now: smoothed round trip (ms), congestion window,
    /// MTU.
    pub rtt_ms: f64,
    pub cwnd: u64,
    pub mtu: u16,
}

/// Datagrams the carrier of `shared` has read from QUIC, the ones it
/// discarded (empty or too large) included.
pub fn datagrams_read(shared: &crate::carrier::NodeShared) -> u64 {
    shared
        .links()
        .iter()
        .map(|l| {
            let s = l.stats();
            s.packets_in + s.rx_discarded
        })
        .sum()
}

impl Quic {
    pub fn of(conn: &Connection) -> Self {
        let ic = conn.iroh_connection();
        let s = ic.stats();
        let paths = ic.paths();
        let path = paths.iter().find(|p| p.is_selected()).map(|p| p.stats());
        Quic {
            sent_packets: s.sent_packets,
            lost_packets: s.lost_packets,
            lost_bytes: s.lost_bytes,
            congestion_events: path.as_ref().map_or(0, |p| p.congestion_events),
            datagrams_out: s.frame_tx.datagram,
            datagrams_in: s.frame_rx.datagram,
            udp_tx_bytes: s.udp_tx.bytes,
            udp_rx_bytes: s.udp_rx.bytes,
            rtt_ms: path.as_ref().map_or(0.0, |p| {
                crate::report::round(p.rtt.as_secs_f64() * 1000.0, 2)
            }),
            cwnd: path.as_ref().map_or(0, |p| p.cwnd),
            mtu: path.as_ref().map_or(0, |p| p.current_mtu),
        }
    }

    /// The counters of all of `conns` added up (path values: the largest
    /// round trip and window, the smallest MTU).
    pub fn sum<'a>(conns: impl IntoIterator<Item = &'a Connection>) -> Self {
        let mut t = Quic::default();
        for c in conns {
            let q = Quic::of(c);
            t.sent_packets += q.sent_packets;
            t.lost_packets += q.lost_packets;
            t.lost_bytes += q.lost_bytes;
            t.congestion_events += q.congestion_events;
            t.datagrams_out += q.datagrams_out;
            t.datagrams_in += q.datagrams_in;
            t.udp_tx_bytes += q.udp_tx_bytes;
            t.udp_rx_bytes += q.udp_rx_bytes;
            t.rtt_ms = t.rtt_ms.max(q.rtt_ms);
            t.cwnd = t.cwnd.max(q.cwnd);
            t.mtu = if t.mtu == 0 { q.mtu } else { t.mtu.min(q.mtu) };
        }
        t
    }

    /// The counters from `before` to `self` (path values: `self`'s).
    pub fn since(&self, before: &Quic) -> Self {
        Quic {
            sent_packets: self.sent_packets.saturating_sub(before.sent_packets),
            lost_packets: self.lost_packets.saturating_sub(before.lost_packets),
            lost_bytes: self.lost_bytes.saturating_sub(before.lost_bytes),
            congestion_events: self
                .congestion_events
                .saturating_sub(before.congestion_events),
            datagrams_out: self.datagrams_out.saturating_sub(before.datagrams_out),
            datagrams_in: self.datagrams_in.saturating_sub(before.datagrams_in),
            udp_tx_bytes: self.udp_tx_bytes.saturating_sub(before.udp_tx_bytes),
            udp_rx_bytes: self.udp_rx_bytes.saturating_sub(before.udp_rx_bytes),
            ..*self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workload(peers: usize) -> Workload {
        Workload {
            peers,
            sets: vec![
                "carrier.kind=\"datagram\"".into(),
                "tcp.mtu=1386".into(),
                "tcp.nagle=false".into(),
                "tcp.ack-delay=40ms".into(),
                "tcp.buffer=64KiB".into(),
            ],
            standin: standin(1 << 20),
            first_request_ms: 3000,
            every_ms: 1000,
            request: 1024,
            response: 4096,
            end_ms: 20_000,
            bulk: vec![Bulk {
                peer: 1,
                download: true,
                start_ms: 5000,
                duration_ms: 10_000,
            }],
        }
    }

    #[test]
    fn both_ends_plan_the_same() {
        let w = workload(300);
        let sc = w.scenario().unwrap();
        assert_eq!(sc.nodes.len(), 301);
        assert_eq!(sc.transfers.len(), 301);
        assert!(!sc.run.sniffer && !sc.run.series);
        assert_eq!(sc.tcp_of(0).rx(), 64 << 10);
        assert_eq!(sc.tcp_of(5).rx(), 1 << 20);
        assert_eq!(sc.tcp_of(5).mtu, 1220);
        let (conns, per_node) = crate::sim::plan_seeded(&sc, Some(7)).unwrap();
        assert_eq!(conns.len(), 301);
        assert_eq!(per_node[0].len(), 301);
        // Each provider has its rr connection; provider 1 the bulk one too.
        assert_eq!(per_node[1].len(), 2);
        assert_eq!(per_node[300].len(), 1);
        // Addresses beyond 250 nodes stay in the requestor's /16.
        assert_eq!(
            sc.nodes[300].addr.unwrap().octets()[..2],
            sc.nodes[0].addr.unwrap().octets()[..2]
        );
        let again = crate::sim::plan_seeded(&w.scenario().unwrap(), Some(7)).unwrap();
        for (a, b) in per_node[1].iter().zip(&again.1[1]) {
            assert_eq!((a.local_port, a.remote_port), (b.local_port, b.remote_port));
        }
    }

    #[test]
    fn several_bulk_connections_to_a_provider() {
        // `--bulk-conns 4`: four transfers of the same phase and provider.
        let mut w = workload(2);
        let one = w.bulk[0].clone();
        w.bulk = vec![one; 4];
        let sc = w.scenario().unwrap();
        assert_eq!(sc.transfers.len(), 2 + 4);
        let (_, per_node) = crate::sim::plan_seeded(&sc, Some(7)).unwrap();
        // Provider 1: its rr connection and the four, each its own.
        assert_eq!(per_node[1].len(), 5);
        assert_eq!(per_node[2].len(), 1);
        let mut ports: Vec<_> = per_node[1]
            .iter()
            .map(|c| (c.local_port, c.remote_port))
            .collect();
        ports.sort_unstable();
        ports.dedup();
        assert_eq!(ports.len(), 5);
    }

    #[test]
    fn refuses_what_it_does_not_run() {
        let mut w = workload(2);
        w.sets.push("carrier.kind=\"stream\"".into());
        assert!(w.scenario().is_err());
        let mut w = workload(2);
        w.sets.push("node.2.tcp.stack=\"kernel\"".into());
        assert!(w.scenario().is_err());
        let mut w = workload(2);
        w.bulk[0].peer = 3;
        assert!(w.scenario().is_err());
        let msg = ToHost::Plan {
            workload: workload(1),
            node: 1,
            requestor: "x".into(),
            mtu: 1161,
            seed: 1,
        };
        let back: ToHost = serde_json::from_str(&serde_json::to_string(&msg).unwrap()).unwrap();
        assert!(matches!(
            back,
            ToHost::Plan {
                node: 1,
                mtu: 1161,
                ..
            }
        ));
    }
}
