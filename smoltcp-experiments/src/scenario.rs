//! The scenario of a `sim` run: a simulated network, the nodes on it (each a
//! golem-p2p endpoint with one smoltcp interface), how their IP packets are
//! carried, and the TCP transfers between them. Read from a TOML file,
//! optionally changed from the command line (`--set key=value`). See
//! README.md for the format and `smoltcp-experiments/scenarios/` for
//! examples.

use std::{
    net::Ipv4Addr,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, anyhow, bail, ensure};
use golem_p2p::{CongestionController, TransportTuning};
use golem_p2p_sim::{
    gns::core::{
        LinkOverrides, NodeKind, QueueLimit, Selector, Topology,
        timeline::{Event, EventAction, Target},
        topology::TopologyBuilder,
        units,
    },
    topology,
};
use serde::{Deserialize, Deserializer, Serialize, de};

use crate::carrier::Pace;

/// The whole scenario, after defaults and overrides.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Scenario {
    /// Free text.
    #[serde(default)]
    pub description: String,
    pub network: Network,
    #[serde(default)]
    pub tcp: Tcp,
    #[serde(default)]
    pub carrier: CarrierConfig,
    #[serde(default)]
    pub quic: Quic,
    #[serde(default)]
    pub run: RunConfig,
    /// Nodes; default one per host of the topology, named as the host.
    #[serde(default, rename = "node")]
    pub nodes: Vec<Node>,
    #[serde(rename = "transfer")]
    pub transfers: Vec<Transfer>,
}

/// The simulated network.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Network {
    /// `pair` (hosts `a` and `b` on one link), `dumbbell` (clients `c1`..
    /// and servers `s1`.. on both sides of one bottleneck link), `star`
    /// (hosts `h1`.. each on its own link to one router). Ignored with
    /// `file`.
    #[serde(default = "default_topology")]
    pub topology: String,
    /// A topology in the simulator's TOML format instead, relative to the
    /// scenario file.
    #[serde(default)]
    pub file: Option<PathBuf>,
    /// One-way delay of the link (pair), the bottleneck (dumbbell) or each
    /// access link (star).
    #[serde(default = "zero_duration", with = "duration_str")]
    pub delay: Duration,
    #[serde(default = "default_rate")]
    pub rate: String,
    /// Queue limit of those links: packets (`1000p`), bytes (`4MiB`) or
    /// time (`50ms`).
    #[serde(default = "default_link_queue")]
    pub queue: String,
    /// Random loss of those links in both directions: `"0.1%"`, or
    /// `{ model = "gilbert-elliott", p = "0.1%", r = "30%" }` (optional
    /// `loss-good`, `loss-bad`).
    #[serde(default)]
    pub loss: Option<Loss>,
    /// Uniform jitter of those links.
    #[serde(default = "zero_duration", with = "duration_str")]
    pub jitter: Duration,
    /// Clients and servers of `dumbbell`.
    #[serde(default = "one")]
    pub clients: usize,
    #[serde(default = "one")]
    pub servers: usize,
    /// Hosts of `star`.
    #[serde(default = "two")]
    pub hosts: usize,
    /// Worker threads of the simulator.
    #[serde(default = "two")]
    pub workers: usize,
    /// How long before a packet is due a simulator worker stops sleeping and
    /// spins, microseconds (0: never spins).
    #[serde(default)]
    pub spin_us: u64,
    /// IP MTU of those links: larger packets are dropped (`mtu_exceeded`).
    /// Default: the simulator's, 1500.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtu: Option<u32>,
    /// `pair` only: the link's MTU changes to `mtu` at `at` (from the start
    /// of the simulator, before the connections and the MTU discovery of
    /// `carrier.mtu = "path"`), e.g. `{ at = "8s", mtu = 1400 }`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtu_step: Option<MtuStep>,
}

/// A change of a link's MTU during the run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MtuStep {
    #[serde(with = "duration_str")]
    pub at: Duration,
    pub mtu: u32,
}

/// A loss model of the scenario's links.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Loss {
    /// Bernoulli, `"0.1%"`.
    Percent(String),
    /// Gilbert-Elliott.
    Model(LossModel),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct LossModel {
    /// `gilbert-elliott` or `bernoulli`.
    pub model: String,
    pub p: String,
    #[serde(default)]
    pub r: Option<String>,
    #[serde(default)]
    pub loss_good: Option<String>,
    #[serde(default)]
    pub loss_bad: Option<String>,
}

/// smoltcp settings, of all nodes unless a node overrides them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Tcp {
    /// IP MTU of the interfaces (the MSS is 40 bytes less). With the
    /// datagram carrier it is lowered to the largest QUIC datagram. A node
    /// may have its own (`node.N.tcp.mtu`); its segments then fit the
    /// smaller of its own and its peer's MSS.
    pub mtu: usize,
    /// Receive and transmit buffer of every TCP socket (unless the two
    /// below are given).
    #[serde(with = "size_str")]
    pub buffer: u64,
    #[serde(
        default,
        with = "opt_size_str",
        skip_serializing_if = "Option::is_none"
    )]
    pub rx_buffer: Option<u64>,
    #[serde(
        default,
        with = "opt_size_str",
        skip_serializing_if = "Option::is_none"
    )]
    pub tx_buffer: Option<u64>,
    /// `none`, `reno` or `cubic`.
    pub cc: crate::spec::Cc,
    pub nagle: bool,
    /// Delayed ACK timeout (`"10ms"`), or `"off"`.
    pub ack_delay: String,
    /// Poll the stack only when packets arrive, the workload moves data or
    /// this period elapses (`"250ms"`, as yagna's VPN does), instead of when
    /// smoltcp's timers ask for it. `"off"`: smoltcp's timers (the default;
    /// for a node to undo the setting of all, `node.N.tcp.poll-tick`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_tick: Option<String>,
    pub checksums: bool,
    /// The TCP stack of the nodes (a node may override it). Kernel nodes
    /// use `mtu` (their TUN device must have it), `cc` (`none`: the
    /// namespace's default) and `nagle`; the buffer, ACK delay, poll tick
    /// and checksum settings are smoltcp's only (the kernel's buffers are
    /// the namespace's `net.ipv4.tcp_rmem` and `tcp_wmem`).
    pub stack: TcpStack,
    /// SACK-based loss recovery (`Socket::set_sack_recovery`): every hole
    /// the receiver reports is sent again at once, not only the first
    /// unacknowledged segment. smoltcp 0.14 with the SACK-recovery patch
    /// only (`patches/`, `router::SMOLTCP_PATCHED`).
    pub sack_recovery: bool,
    /// Lower bound of the retransmission timeout (`Socket::set_min_rto`;
    /// smoltcp's own is 1 s), e.g. `"200ms"`. The patched smoltcp only, as
    /// `sack-recovery`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_rto: Option<String>,
    /// How the sockets of a node share buffer memory with the node's other
    /// sockets to the same peer (`Buffers`); `budget` is the memory of a
    /// pair, per node and direction.
    pub buffers: Buffers,
    #[serde(
        default,
        with = "opt_size_str",
        skip_serializing_if = "Option::is_none"
    )]
    pub budget: Option<u64>,
    /// The least a connection may hold under a shared budget, however many
    /// share it (the VPN's design uses 4 KiB).
    #[serde(with = "size_str")]
    pub budget_floor: u64,
}

/// How the TCP sockets of one node towards one peer use buffer memory.
/// Written `"own"`, `"split"`, `"shared-send"` and `"shared"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Buffers {
    /// Every socket has its own buffers of `rx-buffer` and `tx-buffer`.
    #[default]
    Own,
    /// The pair's `budget` divided by its number of connections (all
    /// transfers between the two nodes), fixed when the socket is made.
    Split,
    /// Send side shared: every socket's buffers have the budget's size,
    /// and a connection keeps at most `max(budget-floor, budget / n)` bytes
    /// in its send buffer, `n` being the pair's connections that have data
    /// to send or unacknowledged (the rule of the VPN's send budget
    /// design). Receive buffers are not limited: works with smoltcp as it
    /// is. With `rx-buffer` set, the receive buffers have that size instead
    /// (the VPN as yagna's golem-p2p branch ships it: 4 MiB to receive, a
    /// send budget of 512 KiB).
    SharedSend,
    /// As `shared-send`, and the receive side shared too: each socket's
    /// unread data plus its advertised window stay within
    /// `max(budget-floor, budget / n)`, `n` being the pair's connections
    /// that received data lately or hold unread data (a connection that
    /// did not counts as one more). Needs smoltcp with the receive-limit
    /// patch (`patches/`, `router::SMOLTCP_RECV_LIMIT`).
    Shared,
}

impl Buffers {
    /// Whether the send side is shared.
    pub fn shares_send(self) -> bool {
        matches!(self, Self::SharedSend | Self::Shared)
    }
}

impl Default for Tcp {
    fn default() -> Self {
        Self {
            mtu: 1500,
            buffer: 4 << 20,
            rx_buffer: None,
            tx_buffer: None,
            cc: crate::spec::Cc::None,
            nagle: true,
            ack_delay: "10ms".into(),
            poll_tick: None,
            checksums: true,
            stack: TcpStack::V014,
            sack_recovery: false,
            min_rto: None,
            buffers: Buffers::Own,
            budget: None,
            budget_floor: 4 << 10,
        }
    }
}

/// Which stack runs a node's TCP: smoltcp 0.14.0 (the crates.io release
/// pinned in `Cargo.toml`), smoltcp 0.8.1 (`ya-smoltcp` 0.1.0, the fork
/// yagna's VPN links), or Linux's own TCP in a network namespace behind a
/// TUN device (builds with the `kernel` feature, after `kernel-netns.sh
/// up`). Written
/// `"0.14"`, `"0.8.1"` and `"kernel"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TcpStack {
    #[default]
    V014,
    V081,
    Kernel,
}

impl TcpStack {
    pub fn name(self) -> &'static str {
        match self {
            TcpStack::V014 => "0.14",
            TcpStack::V081 => "0.8.1",
            TcpStack::Kernel => "kernel",
        }
    }
}

impl std::fmt::Display for TcpStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl Serialize for TcpStack {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for TcpStack {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        /// `--set tcp.stack=0.14` reads as a TOML float.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Any {
            Str(String),
            Float(f64),
        }
        let s = match Any::deserialize(d)? {
            Any::Str(s) => s,
            Any::Float(f) => f.to_string(),
        };
        match s.trim() {
            "0.14" | "0.14.0" => Ok(TcpStack::V014),
            "0.8.1" | "0.8" => Ok(TcpStack::V081),
            "kernel" => Ok(TcpStack::Kernel),
            other => Err(de::Error::custom(format!(
                "tcp stack: \"0.14\", \"0.8.1\" or \"kernel\", not {other:?}"
            ))),
        }
    }
}

impl Tcp {
    pub fn rx(&self) -> usize {
        self.rx_buffer.unwrap_or(self.buffer) as usize
    }

    pub fn tx(&self) -> usize {
        self.tx_buffer.unwrap_or(self.buffer) as usize
    }

    pub fn ack_delay(&self) -> anyhow::Result<Option<Duration>> {
        if self.ack_delay == "off" {
            return Ok(None);
        }
        Ok(Some(parse_duration(&self.ack_delay)?))
    }

    /// `min-rto`, if set.
    pub fn min_rto(&self) -> anyhow::Result<Option<Duration>> {
        self.min_rto.as_deref().map(parse_duration).transpose()
    }

    pub fn poll_tick(&self) -> anyhow::Result<Option<Duration>> {
        let Some(t) = self.poll_tick.as_deref().filter(|t| *t != "off") else {
            return Ok(None);
        };
        let d = parse_duration(t)?;
        ensure!(!d.is_zero(), "tcp.poll-tick must be above 0");
        Ok(Some(d))
    }

    fn check(&self) -> anyhow::Result<()> {
        ensure!(
            (576..=65535).contains(&self.mtu),
            "tcp.mtu must be 576 to 65535"
        );
        // Settings only one version has fail here instead of being
        // ignored. smoltcp 0.8.1 has no congestion control.
        ensure!(
            self.stack != TcpStack::V081 || self.cc == crate::spec::Cc::None,
            "tcp.cc = {:?} needs smoltcp 0.14: smoltcp 0.8.1 has no congestion control (only \"none\")",
            self.cc
        );
        ensure!(
            self.stack != TcpStack::Kernel || crate::kernel::AVAILABLE,
            "tcp.stack = \"kernel\" needs a Linux build with the `kernel` feature \
             (cargo build --release -p smoltcp-experiments --features kernel) \
             and the namespaces of smoltcp-experiments/kernel-netns.sh"
        );
        for (name, v) in [("receive", self.rx()), ("transmit", self.tx())] {
            ensure!(
                (1024..=(256 << 20)).contains(&v),
                "TCP {name} buffer must be 1 KiB to 256 MiB"
            );
        }
        self.ack_delay()?;
        self.poll_tick()?;
        // A kernel node has its own recovery and ignores them (so that a
        // smoltcp node of the same run can use them).
        if self.sack_recovery || self.min_rto.is_some() {
            ensure!(
                crate::router::SMOLTCP_PATCHED && self.stack != TcpStack::V081,
                "tcp.sack-recovery and tcp.min-rto need smoltcp 0.14 with the SACK-recovery \
                 patch (a build made as smoltcp-experiments/patches/README.md says)"
            );
        }
        if let Some(d) = self.min_rto()? {
            ensure!(
                (Duration::from_millis(1)..=Duration::from_secs(60)).contains(&d),
                "tcp.min-rto must be 1 ms to 60 s"
            );
        }
        if self.buffers != Buffers::Own {
            let b = self
                .budget
                .ok_or_else(|| anyhow!("tcp.buffers = {:?} needs tcp.budget", self.buffers))?;
            ensure!(
                (1024..=(256 << 20)).contains(&b),
                "tcp.budget must be 1 KiB to 256 MiB"
            );
            ensure!(
                (1024..=b).contains(&self.budget_floor),
                "tcp.budget-floor must be 1 KiB to tcp.budget"
            );
        }
        // A kernel node has its own buffers and ignores them.
        if self.buffers == Buffers::Shared && self.stack != TcpStack::Kernel {
            ensure!(
                crate::router::SMOLTCP_RECV_LIMIT && self.stack == TcpStack::V014,
                "tcp.buffers = \"shared\" needs smoltcp 0.14 with the receive-limit patch \
                 (a build made as smoltcp-experiments/patches/README.md says); \
                 \"shared-send\" works without it"
            );
        }
        Ok(())
    }

    /// The buffers of a socket on a pair with `n` connections in all
    /// (receive, transmit).
    pub fn socket_buffers(&self, n: usize) -> (usize, usize) {
        let budget = self.budget.unwrap_or(0) as usize;
        match self.buffers {
            Buffers::Own => (self.rx(), self.tx()),
            Buffers::Split => {
                let b = (budget / n.max(1)).max(self.budget_floor as usize);
                (b, b)
            }
            Buffers::SharedSend => (self.rx_buffer.map_or(budget, |b| b as usize), budget),
            Buffers::Shared => (budget, budget),
        }
    }
}

/// What carries the IP packets between two nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CarrierKind {
    /// Length-prefixed packets on one bidirectional QUIC stream per pair
    /// (per lane), back-pressure, nothing dropped.
    Stream,
    /// The same stream behind a queue that drops the newest packet when
    /// full.
    StreamDrop,
    /// Each packet in one QUIC datagram; only TCP repairs loss.
    Datagram,
    /// Datagrams without waiting: a packet that finds `carrier.queue`
    /// packets handed to QUIC and not yet sent is dropped, and the stack is
    /// never refused.
    DatagramDrop,
}

impl CarrierKind {
    /// Whether each packet goes in one QUIC datagram.
    pub fn is_datagram(self) -> bool {
        matches!(self, Self::Datagram | Self::DatagramDrop)
    }

    /// Whether the stack waits while the carrier is full (rather than the
    /// carrier dropping).
    pub fn backpressure(self) -> bool {
        matches!(self, Self::Stream | Self::Datagram)
    }
}

/// How TCP connections between a pair of nodes are spread over streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lanes {
    /// This many streams per pair; a connection's stream is fixed by its
    /// client port.
    Fixed(u32),
    /// One stream per TCP connection.
    PerConnection,
}

impl Serialize for Lanes {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Lanes::Fixed(n) => s.serialize_u32(*n),
            Lanes::PerConnection => s.serialize_str("per-connection"),
        }
    }
}

impl<'de> Deserialize<'de> for Lanes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match Raw::deserialize(d)? {
            Raw::Int(n) if (1..=64).contains(&n) => Ok(Lanes::Fixed(n as u32)),
            Raw::Str(s) if s == "per-connection" => Ok(Lanes::PerConnection),
            Raw::Str(s) => match s.parse::<u32>() {
                Ok(n) if (1..=64).contains(&n) => Ok(Lanes::Fixed(n)),
                _ => Err(de::Error::custom(format!(
                    "lanes: 1 to 64 or \"per-connection\", not {s:?}"
                ))),
            },
            _ => Err(de::Error::custom("lanes: 1 to 64 or \"per-connection\"")),
        }
    }
}

/// The carrier of all pairs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct CarrierConfig {
    pub kind: CarrierKind,
    /// Limit of the queue between a stack and its carrier, per pair and
    /// direction: packets (`"1024p"`) or bytes (`"256KiB"`). Default 256 KiB
    /// for `stream` and `datagram`, 1024 packets for `stream-drop`; for
    /// `datagram-drop` the packets handed to QUIC and not yet sent (a byte
    /// limit counts packets of the MTU), default 64.
    #[serde(default)]
    pub queue: Option<String>,
    /// Streams per pair (stream carriers only).
    #[serde(default = "one_lane")]
    pub lanes: Lanes,
    /// Datagram carriers: the interfaces' IP MTU (never above `tcp.mtu`).
    pub mtu: MtuPolicy,
    /// Datagram carriers: a packet larger than QUIC's datagram limit at the
    /// moment it is sent (after QUIC lowered the path MTU) is dropped, or
    /// sent on a stream of the same connection.
    pub oversized: Oversized,
    /// Datagram carriers: the most the reader takes from QUIC, per second
    /// (`"100mbit"`; a slow reader). Default: as fast as the stack takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_rate: Option<String>,
    /// The datagram carrier (with back-pressure): pace what the writer
    /// hands to QUIC at QUIC's congestion window per round trip of the
    /// selected path (`carrier::Pace`). Off by default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pace: bool,
    /// The least round trip the pacer divides by (`"20ms"`). Default 0:
    /// the measured round trip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_floor: Option<String>,
    /// The pacer's credit at most, in full datagrams (beyond what the rate
    /// brings in a millisecond). Default 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_burst: Option<u32>,
}

impl Default for CarrierConfig {
    fn default() -> Self {
        Self {
            kind: CarrierKind::Stream,
            queue: None,
            lanes: Lanes::Fixed(1),
            mtu: MtuPolicy::Initial,
            oversized: Oversized::Drop,
            read_rate: None,
            pace: false,
            pace_floor: None,
            pace_burst: None,
        }
    }
}

/// The datagram carriers' choice of the interfaces' IP MTU, in bytes of the
/// largest QUIC datagram less one (QUIC drops a queued datagram that is not
/// strictly smaller than a new, lower limit). Written `"initial"` or
/// `"path"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MtuPolicy {
    /// The largest datagram at QUIC's initial path MTU (1200 bytes of UDP
    /// payload, or `quic.initial-mtu`): datagrams that fit the smallest MTU
    /// QUIC ever uses (`quic.min-mtu`), so they always fit.
    #[default]
    Initial,
    /// The largest datagram once MTU discovery has settled, before the
    /// transfers start: datagrams that stop fitting when QUIC lowers the
    /// MTU again (see `oversized`).
    Path,
}

/// What a datagram carrier does with a packet that no longer fits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Oversized {
    /// Drop it (TCP repairs the loss).
    #[default]
    Drop,
    /// Send it on a QUIC stream of the same connection (opened when first
    /// needed; the peer reads it like a stream carrier's).
    Stream,
}

/// A queue limit of the carrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Limit {
    Packets(usize),
    Bytes(usize),
}

impl CarrierConfig {
    /// `read-rate` in bytes per second, if set.
    pub fn read_rate(&self) -> anyhow::Result<Option<u64>> {
        let Some(r) = &self.read_rate else {
            return Ok(None);
        };
        match units::parse_rate(r).map_err(anyhow::Error::msg)? {
            units::Rate::Bps(b) => Ok(Some((b / 8).max(1))),
            units::Rate::Unlimited => Ok(None),
        }
    }

    /// The datagram carrier's pacer, if on (`pace`, `pace-floor`,
    /// `pace-burst`).
    pub fn pace(&self) -> anyhow::Result<Option<Pace>> {
        if !self.pace {
            ensure!(
                self.pace_floor.is_none() && self.pace_burst.is_none(),
                "carrier.pace-floor and carrier.pace-burst need carrier.pace = true"
            );
            return Ok(None);
        }
        ensure!(
            self.kind == CarrierKind::Datagram,
            "carrier.pace applies to the datagram carrier (kind \"datagram\") only"
        );
        let floor = match &self.pace_floor {
            Some(f) => parse_duration(f)?,
            None => Duration::ZERO,
        };
        let burst = self.pace_burst.unwrap_or(2);
        ensure!(burst >= 1, "carrier.pace-burst: at least 1 datagram");
        Ok(Some(Pace { floor, burst }))
    }

    pub fn limit(&self) -> anyhow::Result<Limit> {
        let s = match (&self.queue, self.kind) {
            (Some(q), _) => q.clone(),
            (None, CarrierKind::StreamDrop) => "1024p".into(),
            (None, CarrierKind::DatagramDrop) => "64p".into(),
            (None, _) => "256KiB".into(),
        };
        match units::parse_queue_limit(&s).map_err(anyhow::Error::msg)? {
            QueueLimit::Packets(n) if n > 0 => Ok(Limit::Packets(n as usize)),
            QueueLimit::Bytes(n) if n >= 1024 => Ok(Limit::Bytes(n as usize)),
            _ => bail!("carrier.queue: at least 1 packet or 1 KiB, not {s:?}"),
        }
    }
}

/// QUIC settings (golem-p2p's `TransportTuning`). Sizes accept units.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Quic {
    #[serde(
        default,
        with = "opt_size_str",
        skip_serializing_if = "Option::is_none"
    )]
    pub stream_window: Option<u64>,
    #[serde(
        default,
        with = "opt_size_str",
        skip_serializing_if = "Option::is_none"
    )]
    pub conn_window: Option<u64>,
    #[serde(
        default,
        with = "opt_size_str",
        skip_serializing_if = "Option::is_none"
    )]
    pub send_window: Option<u64>,
    /// `cubic`, `new-reno` or `bbr`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cc: Option<String>,
    #[serde(
        default,
        with = "opt_size_str",
        skip_serializing_if = "Option::is_none"
    )]
    pub initial_window: Option<u64>,
    /// QUIC's datagram send and receive buffers (default 1 MiB and
    /// 1.25 MB).
    #[serde(
        default,
        with = "opt_size_str",
        skip_serializing_if = "Option::is_none"
    )]
    pub datagram_send_buffer: Option<u64>,
    #[serde(
        default,
        with = "opt_size_str",
        skip_serializing_if = "Option::is_none"
    )]
    pub datagram_receive_buffer: Option<u64>,
    /// Path MTU in bytes of UDP payload: where it starts, the least QUIC
    /// goes down to (black-hole detection), and the most MTU discovery
    /// tries (defaults 1200, 1200, 1452).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_mtu: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_mtu: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtu_upper_bound: Option<u16>,
}

impl Quic {
    /// `self` with the fields `over` sets replaced.
    pub fn merged(&self, over: &Quic) -> Quic {
        Quic {
            stream_window: over.stream_window.or(self.stream_window),
            conn_window: over.conn_window.or(self.conn_window),
            send_window: over.send_window.or(self.send_window),
            cc: over.cc.clone().or_else(|| self.cc.clone()),
            initial_window: over.initial_window.or(self.initial_window),
            datagram_send_buffer: over.datagram_send_buffer.or(self.datagram_send_buffer),
            datagram_receive_buffer: over
                .datagram_receive_buffer
                .or(self.datagram_receive_buffer),
            initial_mtu: over.initial_mtu.or(self.initial_mtu),
            min_mtu: over.min_mtu.or(self.min_mtu),
            mtu_upper_bound: over.mtu_upper_bound.or(self.mtu_upper_bound),
        }
    }

    pub fn tuning(&self) -> anyhow::Result<TransportTuning> {
        let mut t = TransportTuning::default();
        if let Some(w) = self.stream_window {
            t.stream_receive_window = w;
        }
        t.receive_window = self.conn_window;
        if let Some(w) = self.send_window {
            t.send_window = w;
        }
        t.congestion_controller = match self.cc.as_deref() {
            None | Some("cubic") => CongestionController::Cubic,
            Some("new-reno") => CongestionController::NewReno,
            Some("bbr") => CongestionController::Bbr,
            Some(c) => bail!("quic.cc: cubic, new-reno or bbr, not {c:?}"),
        };
        t.initial_window = self.initial_window;
        let size = |v: Option<u64>, name: &str| -> anyhow::Result<Option<usize>> {
            v.map(|b| {
                ensure!(
                    (1200..=(1 << 30)).contains(&b),
                    "quic.{name} must be 1200 bytes to 1 GiB"
                );
                Ok(b as usize)
            })
            .transpose()
        };
        t.datagram_send_buffer = size(self.datagram_send_buffer, "datagram-send-buffer")?;
        t.datagram_receive_buffer = size(self.datagram_receive_buffer, "datagram-receive-buffer")?;
        for (name, v) in [
            ("initial-mtu", self.initial_mtu),
            ("min-mtu", self.min_mtu),
            ("mtu-upper-bound", self.mtu_upper_bound),
        ] {
            ensure!(
                v.is_none_or(|m| m >= 1200),
                "quic.{name} must be at least 1200 (QUIC's minimum)"
            );
        }
        t.initial_mtu = self.initial_mtu;
        t.min_mtu = self.min_mtu;
        t.mtu_upper_bound = self.mtu_upper_bound;
        Ok(t)
    }
}

/// How a run is driven and measured.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct RunConfig {
    /// tokio worker threads (all nodes share one runtime).
    pub threads: usize,
    /// The steady rate of a transfer is measured from this fraction of its
    /// duration to its end.
    pub steady_from: f64,
    /// How long a run may take beyond the last transfer's end.
    #[serde(with = "duration_str")]
    pub grace: Duration,
    /// Send a known pattern and check every byte received.
    pub verify: bool,
    /// Sampling interval of the received bytes.
    #[serde(with = "duration_str")]
    pub sample: Duration,
    /// Gaps without progress longer than this count as stalls.
    #[serde(with = "duration_str")]
    pub stall: Duration,
    /// Connect every pair of nodes that has a transfer (QUIC handshake)
    /// before the transfers start. The carrier itself is always opened on
    /// demand, by the first packet.
    pub preconnect: bool,
    /// Record a per-second series of each node's loop, TCP connections,
    /// QUIC connections, carrier queues, threads and simulated links
    /// (`series` in the result).
    pub series: bool,
    /// Classify the TCP packets (the sniffer). Off: no TCP counters (to
    /// measure what the sniffer costs).
    pub sniffer: bool,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            threads: 4,
            steady_from: 0.5,
            grace: Duration::from_secs(30),
            verify: false,
            sample: Duration::from_millis(100),
            stall: Duration::from_millis(200),
            preconnect: true,
            series: false,
            sniffer: true,
        }
    }
}

/// One node: a golem-p2p endpoint on a host and one smoltcp interface.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Node {
    pub name: String,
    /// The simulated host (default: the node's name).
    #[serde(default)]
    pub host: Option<String>,
    /// The virtual IPv4 address of the node's interface (default
    /// 10.99.x.y by position).
    #[serde(default)]
    pub addr: Option<Ipv4Addr>,
    /// QUIC settings of this node over `[quic]`.
    #[serde(default)]
    pub quic: Quic,
    /// TCP buffers of the sockets on this node, over `[tcp]`.
    #[serde(
        default,
        with = "opt_size_str",
        skip_serializing_if = "Option::is_none"
    )]
    pub tcp_buffer: Option<u64>,
    /// The TCP stack of this node, over `tcp.stack`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp_stack: Option<TcpStack>,
    /// smoltcp's congestion control on this node, over `tcp.cc`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp_cc: Option<crate::spec::Cc>,
    /// Any `[tcp]` setting of this node over the one of all, e.g.
    /// `--set node.1.tcp.poll-tick=off` (applied before `tcp-buffer`,
    /// `tcp-stack` and `tcp-cc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp: Option<toml::Table>,
}

/// What a transfer does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// Data one way for `duration` (or until `amount`).
    Bulk,
    /// A request of `request` bytes every `every`, answered with `response`
    /// bytes; the time to the whole answer is measured.
    Requests,
    /// Connections that are opened at `start` and stay open without data
    /// until `start + duration`, then close.
    Idle,
}

/// Which way a bulk transfer's data goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Dir {
    /// The client sends.
    Upload,
    /// The server sends.
    Download,
}

/// TCP connections from `client` to `server`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Transfer {
    /// Name in the output (default `client->server`).
    #[serde(default)]
    pub name: Option<String>,
    pub client: String,
    pub server: String,
    #[serde(default = "default_kind")]
    pub kind: Kind,
    #[serde(default = "default_dir")]
    pub direction: Dir,
    /// Parallel TCP connections.
    #[serde(default = "one")]
    pub connections: usize,
    /// When the client connects, from the start of the run.
    #[serde(default = "zero_duration", with = "duration_str")]
    pub start: Duration,
    /// Connection `k` of the transfer connects `k * stagger` after `start`
    /// (connections joining one after another); all stop at `start +
    /// duration`.
    #[serde(
        default = "zero_duration",
        with = "duration_str",
        skip_serializing_if = "Duration::is_zero"
    )]
    pub stagger: Duration,
    /// How long data is sent (bulk) or requests are made.
    #[serde(default = "default_duration", with = "duration_str")]
    pub duration: Duration,
    /// Stop earlier once all connections together sent this much (bulk).
    #[serde(
        default,
        with = "opt_size_str",
        skip_serializing_if = "Option::is_none"
    )]
    pub amount: Option<u64>,
    /// Requests: interval, request and response size.
    #[serde(default = "default_every", with = "duration_str")]
    pub every: Duration,
    #[serde(default = "default_small")]
    pub request: usize,
    #[serde(default = "default_small")]
    pub response: usize,
    /// Bulk: the most the receiving application reads, per second
    /// (`"200mbit"`; a slow reader), until the transfer's end, after which
    /// it reads what is left at once; `"0"`: it reads nothing until then (a
    /// stalled reader). Default: as fast as data comes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_rate: Option<String>,
}

impl Transfer {
    /// `read-rate` in bytes per second, if set; 0: no reads until the end.
    pub fn read_rate(&self) -> anyhow::Result<Option<u64>> {
        let Some(r) = &self.read_rate else {
            return Ok(None);
        };
        if r.trim().trim_end_matches(char::is_alphabetic).trim() == "0" {
            return Ok(Some(0));
        }
        match units::parse_rate(r).map_err(anyhow::Error::msg)? {
            units::Rate::Bps(b) => Ok(Some((b / 8).max(1))),
            units::Rate::Unlimited => Ok(None),
        }
    }

    /// When connection `k` connects, from the start of the run.
    pub fn start_of(&self, k: usize) -> Duration {
        self.start + self.stagger * k as u32
    }

    pub fn label(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("{}->{}", self.client, self.server))
    }
}

fn default_topology() -> String {
    "pair".into()
}
fn default_rate() -> String {
    "unlimited".into()
}
fn default_link_queue() -> String {
    "1000p".into()
}
fn zero_duration() -> Duration {
    Duration::ZERO
}
fn default_duration() -> Duration {
    Duration::from_secs(10)
}
fn default_every() -> Duration {
    Duration::from_millis(200)
}
fn default_small() -> usize {
    100
}
fn one() -> usize {
    1
}
fn two() -> usize {
    2
}
fn one_lane() -> Lanes {
    Lanes::Fixed(1)
}
fn default_kind() -> Kind {
    Kind::Bulk
}
fn default_dir() -> Dir {
    Dir::Upload
}

/// An integer or a string, for values that take either.
#[derive(Deserialize)]
#[serde(untagged)]
enum Raw {
    Int(u64),
    Str(String),
}

/// A size: an integer (bytes) or a string with a unit (`"4MiB"`, `"1250kB"`).
pub fn parse_size(s: &str) -> anyhow::Result<u64> {
    if let Ok(n) = s.trim().parse::<u64>() {
        return Ok(n);
    }
    units::parse_size(s).map_err(anyhow::Error::msg)
}

/// A duration with a unit (`"45ms"`, `"10s"`).
pub fn parse_duration(s: &str) -> anyhow::Result<Duration> {
    units::parse_duration(s)
        .map(Duration::from_nanos)
        .map_err(anyhow::Error::msg)
}

fn fmt_duration(d: &Duration) -> String {
    units::format_duration(d.as_nanos() as u64)
}

mod size_str {
    use super::*;

    pub fn serialize<S: serde::Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(*v)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        match Raw::deserialize(d)? {
            Raw::Int(n) => Ok(n),
            Raw::Str(s) => parse_size(&s).map_err(de::Error::custom),
        }
    }
}

mod opt_size_str {
    use super::*;

    pub fn serialize<S: serde::Serializer>(v: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(n) => s.serialize_u64(*n),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        super::size_str::deserialize(d).map(Some)
    }
}

mod duration_str {
    use super::*;

    pub fn serialize<S: serde::Serializer>(v: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&fmt_duration(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        let s = String::deserialize(d)?;
        parse_duration(&s).map_err(de::Error::custom)
    }
}

fn percent(s: &str) -> anyhow::Result<f64> {
    units::parse_percent(s).map_err(anyhow::Error::msg)
}

impl Loss {
    pub fn selector(&self) -> anyhow::Result<Selector> {
        Ok(match self {
            Loss::Percent(p) => Selector::bernoulli(percent(p)?),
            Loss::Model(m) => match m.model.as_str() {
                "bernoulli" => Selector::bernoulli(percent(&m.p)?),
                "gilbert-elliott" => Selector::GilbertElliott {
                    p: percent(&m.p)?,
                    r: percent(m.r.as_deref().ok_or_else(|| anyhow!("loss.r is missing"))?)?,
                    loss_good: m.loss_good.as_deref().map_or(Ok(0.0), percent)?,
                    loss_bad: m.loss_bad.as_deref().map_or(Ok(1.0), percent)?,
                },
                other => bail!("loss.model: bernoulli or gilbert-elliott, not {other:?}"),
            },
        })
    }
}

impl Network {
    /// The link parameters the built-in topologies use.
    pub fn link(&self) -> anyhow::Result<LinkOverrides> {
        let mut l = LinkOverrides::default()
            .delay(self.delay)
            .rate(units::parse_rate(&self.rate).map_err(anyhow::Error::msg)?)
            .queue(units::parse_queue_limit(&self.queue).map_err(anyhow::Error::msg)?);
        if let Some(loss) = &self.loss {
            l = l.loss(loss.selector()?);
        }
        if !self.jitter.is_zero() {
            l = l.jitter(self.jitter);
        }
        if let Some(m) = self.mtu {
            ensure!(
                (1280..=65535).contains(&m),
                "network.mtu must be 1280 to 65535"
            );
            l = l.mtu(m);
        }
        Ok(l)
    }

    /// Builds the topology (`base`: the directory of the scenario file).
    pub fn topology(&self, base: &Path) -> anyhow::Result<Topology> {
        if let Some(f) = &self.file {
            return topology::load(&base.join(f));
        }
        if let Some(step) = &self.mtu_step {
            ensure!(
                self.topology == "pair",
                "network.mtu-step needs the pair topology"
            );
            ensure!(
                (1280..=65535).contains(&step.mtu),
                "network.mtu-step: an MTU of 1280 to 65535"
            );
            // As `topology::two_hosts`, with the change.
            let mut b = TopologyBuilder::new();
            b.host("a").ip("10.0.0.1".parse().expect("an address"));
            b.host("b").ip("10.0.0.2".parse().expect("an address"));
            b.link("a", "b").params(self.link()?);
            b.event(Event::new(
                step.at.as_nanos() as u64,
                Target::Link("a--b".into()),
                EventAction::Set(LinkOverrides::default().mtu(step.mtu)),
            ));
            return Ok(b.build()?);
        }
        match self.topology.as_str() {
            "pair" => topology::two_hosts(self.link()?),
            "dumbbell" => topology::dumbbell(self.clients, self.servers, self.link()?, None),
            "star" => topology::star(self.hosts, self.link()?),
            t => bail!("network.topology: pair, dumbbell or star, not {t:?}"),
        }
    }
}

/// Reads a scenario file and applies `sets` (`a.b.c=value`, in order).
/// Returns the scenario and the directory relative paths are taken from.
pub fn load(path: &Path, sets: &[String]) -> anyhow::Result<(Scenario, PathBuf)> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let base = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok((parse(&text, sets)?, base))
}

/// Parses a scenario and applies `sets`.
pub fn parse(text: &str, sets: &[String]) -> anyhow::Result<Scenario> {
    let mut doc: toml::Table = toml::from_str(text).context("parsing the scenario")?;
    for s in sets {
        apply_set(&mut doc, s).with_context(|| format!("--set {s}"))?;
    }
    let mut sc: Scenario = toml::Value::Table(doc)
        .try_into()
        .context("reading the scenario")?;
    sc.complete()?;
    Ok(sc)
}

/// Sets `path=value` in `doc`. The path is dot-separated; a number selects
/// an element of an array of tables (`transfer.0.connections=4`). The value
/// is read as TOML (`4`, `true`, `"x"`, `{ ... }`) or else taken as a
/// string (`4MiB`, `45ms`).
fn apply_set(doc: &mut toml::Table, set: &str) -> anyhow::Result<()> {
    let (path, value) = set
        .split_once('=')
        .ok_or_else(|| anyhow!("expected key=value"))?;
    let value: toml::Value = match toml::from_str::<toml::Table>(&format!("v = {value}")) {
        Ok(mut t) => t.remove("v").expect("parsed"),
        Err(_) => toml::Value::String(value.to_string()),
    };
    let keys: Vec<&str> = path.trim().split('.').collect();
    ensure!(keys.iter().all(|k| !k.is_empty()), "empty key in {path:?}");
    let mut root = toml::Value::Table(std::mem::take(doc));
    let r = set_in(&mut root, &keys, value);
    if let toml::Value::Table(t) = root {
        *doc = t;
    }
    r
}

fn set_in(cur: &mut toml::Value, keys: &[&str], value: toml::Value) -> anyhow::Result<()> {
    let (k, rest) = keys.split_first().expect("non-empty");
    let slot = match cur {
        toml::Value::Table(t) => t
            .entry(k.to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new())),
        toml::Value::Array(a) => {
            let i: usize = k
                .parse()
                .map_err(|_| anyhow!("{k}: a list needs an index (e.g. transfer.0.start)"))?;
            let n = a.len();
            a.get_mut(i)
                .ok_or_else(|| anyhow!("index {i} beyond the {n} elements"))?
        }
        _ => bail!("{k}: the parent is not a table or list"),
    };
    if rest.is_empty() {
        *slot = value;
        Ok(())
    } else {
        set_in(slot, rest, value)
    }
}

impl Scenario {
    /// Fills in defaults that depend on the rest and checks the whole.
    fn complete(&mut self) -> anyhow::Result<()> {
        self.tcp.check()?;
        self.carrier.limit()?;
        self.carrier.read_rate()?;
        self.carrier.pace()?;
        self.quic.tuning()?;
        if self.carrier.kind.is_datagram() {
            ensure!(
                self.carrier.lanes == Lanes::Fixed(1),
                "carrier.lanes applies to stream carriers only"
            );
        } else {
            ensure!(
                self.carrier.mtu == MtuPolicy::Initial
                    && self.carrier.oversized == Oversized::Drop
                    && self.carrier.read_rate.is_none(),
                "carrier.mtu, carrier.oversized and carrier.read-rate apply to datagram carriers only"
            );
        }
        ensure!((1..=64).contains(&self.run.threads), "run.threads: 1 to 64");
        ensure!(
            (0.0..1.0).contains(&self.run.steady_from),
            "run.steady-from: 0 to below 1"
        );
        for (i, n) in self.nodes.iter_mut().enumerate() {
            if n.host.is_none() {
                n.host = Some(n.name.clone());
            }
            if n.addr.is_none() {
                n.addr = Some(Ipv4Addr::new(10, 99, (i / 250) as u8, (i % 250 + 1) as u8));
            }
            n.quic.tuning()?;
        }
        for i in 0..self.nodes.len() {
            self.try_tcp_of(i)
                .and_then(|t| t.check())
                .with_context(|| format!("node {}", self.nodes[i].name))?;
        }
        ensure!(!self.transfers.is_empty(), "no [[transfer]]");
        for t in &self.transfers {
            ensure!(
                t.client != t.server,
                "a transfer from {} to itself",
                t.client
            );
            ensure!(
                (1..=256).contains(&t.connections),
                "transfer connections: 1 to 256"
            );
            ensure!(!t.duration.is_zero(), "transfer duration must be above 0");
            ensure!(
                t.stagger * (t.connections as u32 - 1) < t.duration,
                "transfer {}: the last connection must join before the end (stagger)",
                t.label()
            );
            t.read_rate()?;
            ensure!(
                t.read_rate.is_none() || t.kind == Kind::Bulk,
                "transfer {}: read-rate applies to bulk transfers only",
                t.label()
            );
            if t.kind == Kind::Requests {
                ensure!(t.connections == 1, "requests use one connection");
                ensure!(
                    (1..=1 << 20).contains(&t.request) && (1..=1 << 20).contains(&t.response),
                    "request and response: 1 byte to 1 MiB"
                );
            }
        }
        Ok(())
    }

    /// The nodes, from `[[node]]` or one per host of `topo`.
    pub fn resolve_nodes(&mut self, topo: &Topology) -> anyhow::Result<()> {
        if self.nodes.is_empty() {
            for (i, n) in topo.nodes.iter().enumerate() {
                if n.kind != NodeKind::Host || topo.node_addrs(i).next().is_none() {
                    continue;
                }
                self.nodes.push(Node {
                    name: n.name.clone(),
                    host: Some(n.name.clone()),
                    addr: None,
                    quic: Quic::default(),
                    tcp_buffer: None,
                    tcp_stack: None,
                    tcp_cc: None,
                    tcp: None,
                });
            }
            self.complete()?;
        }
        for n in &self.nodes {
            let host = n.host.as_deref().unwrap_or(&n.name);
            ensure!(
                topo.node_id(host).is_some(),
                "node {}: no host {host:?} in the topology",
                n.name
            );
        }
        let mut names: Vec<&str> = self.nodes.iter().map(|n| n.name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        ensure!(names.len() == self.nodes.len(), "node names must be unique");
        for t in &self.transfers {
            for who in [&t.client, &t.server] {
                ensure!(
                    self.node_index(who).is_some(),
                    "transfer {}: no node {who:?}",
                    t.label()
                );
            }
        }
        Ok(())
    }

    pub fn node_index(&self, name: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.name == name)
    }

    /// The QUIC settings of node `i`.
    pub fn tuning(&self, i: usize) -> anyhow::Result<TransportTuning> {
        self.quic.merged(&self.nodes[i].quic).tuning()
    }

    /// The TCP settings of the sockets of node `i` (checked when the
    /// scenario was read).
    pub fn tcp_of(&self, i: usize) -> Tcp {
        self.try_tcp_of(i)
            .expect("the node's TCP settings were checked")
    }

    /// The largest interface MTU of the nodes: the carriers' limit, before
    /// a router's or a datagram's lowers it.
    pub fn max_mtu(&self) -> usize {
        (0..self.nodes.len())
            .map(|i| self.tcp_of(i).mtu)
            .max()
            .unwrap_or(self.tcp.mtu)
    }

    /// The IP MTU of node `i`'s interface where the carriers take packets
    /// of at most `carrier` bytes: its own `tcp.mtu` within that.
    pub fn iface_mtu(&self, i: usize, carrier: usize) -> usize {
        self.tcp_of(i).mtu.min(carrier)
    }

    fn try_tcp_of(&self, i: usize) -> anyhow::Result<Tcp> {
        let mut t = self.tcp.clone();
        if let Some(over) = &self.nodes[i].tcp {
            let mut all = toml::Table::try_from(&t).context("the TCP settings")?;
            all.extend(over.clone());
            t = Tcp::deserialize(all).context("node.N.tcp")?;
        }
        if let Some(b) = self.nodes[i].tcp_buffer {
            t.buffer = b;
            t.rx_buffer = None;
            t.tx_buffer = None;
        }
        if let Some(s) = self.nodes[i].tcp_stack {
            t.stack = s;
        }
        if let Some(cc) = self.nodes[i].tcp_cc {
            t.cc = cc;
        }
        Ok(t)
    }

    /// When the last transfer ends, from the start of the run.
    pub fn end(&self) -> Duration {
        self.transfers
            .iter()
            .map(|t| t.start + t.duration)
            .max()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAIR: &str = r#"
        [network]
        topology = "pair"
        delay = "18ms"
        rate = "1gbit"
        queue = "4MiB"

        [tcp]
        mtu = 1500
        buffer = "4MiB"
        cc = "reno"
        nagle = true
        ack-delay = "10ms"
        checksums = true

        [[transfer]]
        client = "a"
        server = "b"
        duration = "5s"
    "#;

    #[test]
    fn parses_and_overrides() {
        let sc = parse(
            PAIR,
            &[
                "tcp.buffer=1MiB".into(),
                "carrier.kind=datagram".into(),
                "network.loss=0.1%".into(),
                "quic.cc=bbr".into(),
                "quic.stream-window=16MiB".into(),
                "run.verify=true".into(),
            ],
        )
        .unwrap();
        assert_eq!(sc.tcp.buffer, 1 << 20);
        assert_eq!(sc.carrier.kind, CarrierKind::Datagram);
        assert_eq!(sc.carrier.limit().unwrap(), Limit::Bytes(256 << 10));
        assert!(sc.run.verify);
        let t = sc.quic.tuning().unwrap();
        assert_eq!(t.stream_receive_window, 16 << 20);
        assert_eq!(t.congestion_controller, CongestionController::Bbr);
        assert!(matches!(sc.network.link().unwrap(), LinkOverrides { .. }));
        assert_eq!(sc.transfers[0].duration, Duration::from_secs(5));
        assert_eq!(sc.end(), Duration::from_secs(5));
    }

    #[test]
    fn nodes_may_have_their_own_mtu() {
        // A VM whose runtime sets its interface, next to the requestor.
        let nodes = format!("{PAIR}\n[[node]]\nname = \"a\"\n[[node]]\nname = \"b\"\n");
        let sc = parse(
            &nodes,
            &["tcp.mtu=1386".into(), "node.1.tcp.mtu=1220".into()],
        )
        .unwrap();
        assert_eq!(sc.max_mtu(), 1386);
        assert_eq!((sc.iface_mtu(0, 1386), sc.iface_mtu(1, 1386)), (1386, 1220));
        assert_eq!((sc.iface_mtu(0, 1161), sc.iface_mtu(1, 1161)), (1161, 1161));
        assert!(parse(&nodes, &["node.1.tcp.mtu=500".into()]).is_err());
    }

    #[test]
    fn datagram_carrier_settings() {
        let sc = parse(
            PAIR,
            &[
                "carrier.kind=datagram".into(),
                "carrier.mtu=path".into(),
                "carrier.oversized=stream".into(),
                "carrier.read-rate=200mbit".into(),
                "quic.datagram-send-buffer=256KiB".into(),
                "quic.min-mtu=1452".into(),
                "quic.mtu-upper-bound=1472".into(),
                "network.mtu=9000".into(),
                r#"network.mtu-step={ at = "8s", mtu = 1400 }"#.into(),
            ],
        )
        .unwrap();
        assert_eq!(sc.carrier.mtu, MtuPolicy::Path);
        assert_eq!(sc.carrier.oversized, Oversized::Stream);
        assert_eq!(sc.carrier.read_rate().unwrap(), Some(25_000_000));
        let t = sc.quic.tuning().unwrap();
        assert_eq!(t.datagram_send_buffer, Some(256 << 10));
        assert_eq!((t.min_mtu, t.mtu_upper_bound), (Some(1452), Some(1472)));
        assert_eq!((t.initial_mtu, t.datagram_receive_buffer), (None, None));
        // The MTU change is an event of the pair's link.
        let topo = sc.network.topology(Path::new(".")).unwrap();
        assert_eq!(topo.timeline.events().len(), 1);
        // Only the datagram carriers take them, only the pair the MTU step.
        for set in ["carrier.mtu=path", "carrier.oversized=stream"] {
            assert!(parse(PAIR, &[set.into()]).is_err(), "{set}");
        }
        let sc = parse(
            PAIR,
            &[
                "network.topology=star".into(),
                r#"network.mtu-step={ at = "8s", mtu = 1400 }"#.into(),
            ],
        );
        assert!(sc.is_err() || sc.unwrap().network.topology(Path::new(".")).is_err());
    }

    #[test]
    fn carrier_pacer_settings() {
        let dgram = || "carrier.kind=\"datagram\"".to_string();
        let sc = parse(PAIR, &[dgram()]).unwrap();
        assert_eq!(sc.carrier.pace().unwrap(), None);
        for floor in [None, Some("carrier.pace-floor=0ms")] {
            let mut sets = vec![dgram(), "carrier.pace=true".to_string()];
            sets.extend(floor.map(String::from));
            let sc = parse(PAIR, &sets).unwrap();
            assert_eq!(
                sc.carrier.pace().unwrap(),
                Some(Pace {
                    floor: Duration::ZERO,
                    burst: 2
                })
            );
        }
        let sc = parse(
            PAIR,
            &[
                dgram(),
                "carrier.pace=true".into(),
                "carrier.pace-floor=20ms".into(),
                "carrier.pace-burst=4".into(),
            ],
        )
        .unwrap();
        assert_eq!(
            sc.carrier.pace().unwrap(),
            Some(Pace {
                floor: Duration::from_millis(20),
                burst: 4
            })
        );
        // Not without the switch, the datagram carrier only (with
        // back-pressure), a credit of a datagram at least.
        for sets in [
            vec![dgram(), "carrier.pace-floor=20ms".into()],
            vec!["carrier.pace=true".into()],
            vec![
                "carrier.kind=\"datagram-drop\"".into(),
                "carrier.pace=true".into(),
            ],
            vec![
                dgram(),
                "carrier.pace=true".into(),
                "carrier.pace-burst=0".into(),
            ],
        ] {
            assert!(parse(PAIR, &sets).is_err(), "{sets:?}");
        }
    }

    #[test]
    fn drop_carrier_defaults_to_packets() {
        let sc = parse(PAIR, &["carrier.kind=\"stream-drop\"".into()]).unwrap();
        assert_eq!(sc.carrier.limit().unwrap(), Limit::Packets(1024));
        let sc = parse(PAIR, &["carrier.kind=\"datagram-drop\"".into()]).unwrap();
        assert_eq!(sc.carrier.limit().unwrap(), Limit::Packets(64));
        assert!(sc.carrier.kind.is_datagram() && !sc.carrier.kind.backpressure());
        let sc = parse(
            PAIR,
            &["carrier.queue=64p".into(), "carrier.lanes=4".into()],
        )
        .unwrap();
        assert_eq!(sc.carrier.limit().unwrap(), Limit::Packets(64));
        assert_eq!(sc.carrier.lanes, Lanes::Fixed(4));
        let sc = parse(PAIR, &["carrier.lanes=per-connection".into()]).unwrap();
        assert_eq!(sc.carrier.lanes, Lanes::PerConnection);
    }

    #[test]
    fn gilbert_elliott_loss() {
        let sc = parse(
            PAIR,
            &[r#"network.loss={ model = "gilbert-elliott", p = "0.05%", r = "50%" }"#.into()],
        )
        .unwrap();
        let s = sc.network.loss.as_ref().unwrap().selector().unwrap();
        assert_eq!(
            s,
            Selector::GilbertElliott {
                p: 0.0005,
                r: 0.5,
                loss_good: 0.0,
                loss_bad: 1.0
            }
        );
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse(PAIR, &["tcp.mtu=100".into()]).is_err());
        assert!(parse(PAIR, &["network.bogus=1".into()]).is_err());
        assert!(parse(PAIR, &["quic.cc=vegas".into()]).is_err());
        assert!(parse(PAIR, &["carrier.queue=0p".into()]).is_err());
    }

    #[test]
    fn tcp_stack_choice() {
        let none = "tcp.cc=none".to_string();
        let sc = parse(PAIR, &[]).unwrap();
        assert_eq!(sc.tcp.stack, TcpStack::V014);
        // `0.14` reads as a TOML float, `0.8.1` as a string.
        let sc = parse(PAIR, &["tcp.stack=0.14".into()]).unwrap();
        assert_eq!(sc.tcp.stack, TcpStack::V014);
        let sc = parse(PAIR, &["tcp.stack=0.8.1".into(), none.clone()]).unwrap();
        assert_eq!(sc.tcp.stack, TcpStack::V081);
        assert!(parse(PAIR, &["tcp.stack=0.9".into(), none.clone()]).is_err());
        // Congestion control exists in 0.14 only.
        let e = parse(PAIR, &["tcp.stack=0.8.1".into()]).unwrap_err();
        assert!(format!("{e:#}").contains("no congestion control"), "{e:#}");
        // Per node.
        let nodes = format!("{PAIR}\n[[node]]\nname = \"a\"\n[[node]]\nname = \"b\"\n");
        let e = parse(&nodes, &["node.1.tcp-stack=0.8.1".into()]).unwrap_err();
        assert!(format!("{e:#}").contains("node b"), "{e:#}");
        let sc = parse(&nodes, &["node.1.tcp-stack=0.8.1".into(), none]).unwrap();
        assert_eq!(sc.tcp_of(0).stack, TcpStack::V014);
        assert_eq!(sc.tcp_of(1).stack, TcpStack::V081);
        // A 0.8.1 node next to a 0.14 node with congestion control.
        let sc = parse(
            &nodes,
            &["node.0.tcp-stack=0.8.1".into(), "node.0.tcp-cc=none".into()],
        )
        .unwrap();
        assert_eq!(sc.tcp_of(0).cc, crate::spec::Cc::None);
        assert_eq!(sc.tcp_of(1).cc, crate::spec::Cc::Reno);
        assert_eq!(sc.tcp_of(1).stack, TcpStack::V014);
        // Any TCP setting per node: a VM next to the VPN's requestor.
        let sc = parse(
            &nodes,
            &[
                "tcp.stack=0.8.1".into(),
                "tcp.cc=none".into(),
                "tcp.poll-tick=250ms".into(),
                "node.1.tcp.stack=0.14".into(),
                "node.1.tcp.cc=cubic".into(),
                "node.1.tcp.poll-tick=off".into(),
                "node.1.tcp.ack-delay=40ms".into(),
            ],
        )
        .unwrap();
        assert_eq!(
            sc.tcp_of(0).poll_tick().unwrap(),
            Some(Duration::from_millis(250))
        );
        assert_eq!(sc.tcp_of(0).stack, TcpStack::V081);
        let vm = sc.tcp_of(1);
        assert_eq!((vm.stack, vm.cc), (TcpStack::V014, crate::spec::Cc::Cubic));
        assert_eq!(vm.poll_tick().unwrap(), None);
        assert_eq!(vm.ack_delay().unwrap(), Some(Duration::from_millis(40)));
        let e = parse(&nodes, &["node.1.tcp.bogus=1".into()]).unwrap_err();
        assert!(format!("{e:#}").contains("node b"), "{e:#}");
        // The kernel's stack needs the `kernel` feature.
        let r = parse(&nodes, &["node.1.tcp-stack=kernel".into()]);
        if crate::kernel::AVAILABLE {
            assert_eq!(r.unwrap().tcp_of(1).stack, TcpStack::Kernel);
        } else {
            let e = r.unwrap_err();
            assert!(format!("{e:#}").contains("`kernel` feature"), "{e:#}");
        }
    }

    #[test]
    fn buffer_arrangements() {
        let sets = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let sc = parse(PAIR, &[]).unwrap();
        assert_eq!(sc.tcp.buffers, Buffers::Own);
        assert_eq!(sc.tcp.socket_buffers(20), (4 << 20, 4 << 20));
        // A static split of the pair's budget, at least the floor.
        let sc = parse(PAIR, &sets(&["tcp.buffers=split", "tcp.budget=32MiB"])).unwrap();
        assert_eq!(sc.tcp.budget_floor, 4 << 10);
        assert_eq!(sc.tcp.socket_buffers(1), (32 << 20, 32 << 20));
        assert_eq!(sc.tcp.socket_buffers(16), (2 << 20, 2 << 20));
        let sc = parse(PAIR, &sets(&["tcp.buffers=split", "tcp.budget=64KiB"])).unwrap();
        assert_eq!(sc.tcp.socket_buffers(20), (4 << 10, 4 << 10));
        // Shared: every socket has room for the whole budget.
        let sc = parse(
            PAIR,
            &sets(&[
                "tcp.buffers=\"shared-send\"",
                "tcp.budget=8MiB",
                "tcp.budget-floor=16KiB",
            ]),
        )
        .unwrap();
        assert!(sc.tcp.buffers.shares_send());
        assert_eq!(sc.tcp.budget_floor, 16 << 10);
        assert_eq!(sc.tcp.socket_buffers(20), (8 << 20, 8 << 20));
        // With its own receive buffer (the VPN of yagna's golem-p2p branch).
        let sc = parse(
            PAIR,
            &sets(&[
                "tcp.buffers=\"shared-send\"",
                "tcp.budget=512KiB",
                "tcp.rx-buffer=4MiB",
            ]),
        )
        .unwrap();
        assert_eq!(sc.tcp.socket_buffers(5), (4 << 20, 512 << 10));
        // The share rule.
        assert_eq!(crate::router::share(32 << 20, 20, 4096), (32 << 20) / 20);
        assert_eq!(crate::router::share(64 << 10, 20, 4096), 4096);
        assert_eq!(crate::router::share(1 << 20, 0, 4096), 1 << 20);
        // A budget is needed, the floor within it.
        assert!(parse(PAIR, &sets(&["tcp.buffers=split"])).is_err());
        assert!(
            parse(
                PAIR,
                &sets(&[
                    "tcp.buffers=split",
                    "tcp.budget=1MiB",
                    "tcp.budget-floor=2MiB"
                ])
            )
            .is_err()
        );
        assert!(parse(PAIR, &sets(&["tcp.buffers=pooled", "tcp.budget=1MiB"])).is_err());
        // The shared receive side needs smoltcp with the receive limit.
        let r = parse(PAIR, &sets(&["tcp.buffers=shared", "tcp.budget=8MiB"]));
        assert_eq!(r.is_ok(), crate::router::SMOLTCP_RECV_LIMIT);
        if let Err(e) = r {
            assert!(format!("{e:#}").contains("receive-limit"), "{e:#}");
        }
    }

    #[test]
    fn staggered_idle_and_stalled() {
        let sets = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let sc = parse(
            PAIR,
            &sets(&[
                "transfer.0.connections=4",
                "transfer.0.stagger=\"1s\"",
                "transfer.0.read-rate=\"0\"",
            ]),
        )
        .unwrap();
        let t = &sc.transfers[0];
        assert_eq!(t.start_of(0), Duration::ZERO);
        assert_eq!(t.start_of(3), Duration::from_secs(3));
        assert_eq!(t.read_rate().unwrap(), Some(0));
        let sc = parse(PAIR, &sets(&["transfer.0.read-rate=\"8mbit\""])).unwrap();
        assert_eq!(sc.transfers[0].read_rate().unwrap(), Some(1_000_000));
        // The last connection joins before the end (5 s).
        assert!(
            parse(
                PAIR,
                &sets(&["transfer.0.connections=6", "transfer.0.stagger=\"1s\""])
            )
            .is_err()
        );
        let sc = parse(
            PAIR,
            &sets(&["transfer.0.kind=idle", "transfer.0.connections=3"]),
        )
        .unwrap();
        assert_eq!(sc.transfers[0].kind, Kind::Idle);
        // A reader's rate is for bulk transfers.
        assert!(
            parse(
                PAIR,
                &sets(&["transfer.0.kind=idle", "transfer.0.read-rate=\"8mbit\""])
            )
            .is_err()
        );
    }

    #[test]
    fn nodes_default_to_hosts() {
        let mut sc = parse(PAIR, &[]).unwrap();
        let topo = sc.network.topology(Path::new(".")).unwrap();
        sc.resolve_nodes(&topo).unwrap();
        let names: Vec<&str> = sc.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(sc.nodes[1].addr, Some(Ipv4Addr::new(10, 99, 0, 2)));
    }
}
