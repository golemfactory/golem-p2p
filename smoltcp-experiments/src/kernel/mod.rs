//! Kernel nodes of `sim` (`tcp.stack = "kernel"`): Linux's own TCP instead
//! of smoltcp.
//!
//! A kernel node owns a TUN device in a network namespace of its own,
//! `gp2pk<i>` for node `i`, made by `kernel-netns.sh` (the only part that
//! needs root). In each namespace an agent runs as the normal user
//! (`smoltcp-experiments kernel-agent`, started by the script); `sim`
//! talks to it over a Unix socket in `$GP2PK_DIR`:
//!
//! 1. `sim` sends the node's plan (its connections, as for a smoltcp node);
//! 2. the agent opens the TUN device (in its namespace, where the device
//!    is), checks its MTU and address, listens on the servers' ports, and
//!    passes the device's descriptor back (`SCM_RIGHTS`);
//! 3. at the start of the run the agent runs the workload on ordinary
//!    kernel sockets in the namespace, and reports the bytes received as
//!    they come; `sim` moves the IP packets between the TUN descriptor and
//!    the carriers (`node.rs`), routed by destination address and port as
//!    for a smoltcp node;
//! 4. at the end the agent sends each connection's result, with the
//!    kernel's TCP_INFO (sock_diag), and the namespace's counters.
//!
//! So the kernel's TCP runs in the agent's process and, for the packets
//! `sim` writes into the device, in `sim`'s (Linux processes a packet
//! written to a TUN device in the writer's context).
//!
//! The same agent serves `listen` (the router carrier's far end, with
//! `node.1.tcp.stack = "kernel"` and `--kernel-agent`) and
//! `ya-relay-measure`'s listener (`--vm kernel`): there it stands for a
//! provider's VM, behind a TAP device (Ethernet frames, as a VM's
//! interface), in a namespace of `harness/relay-test/netns.sh`.

use serde::{Deserialize, Serialize};

/// Whether this build runs kernel nodes.
pub const AVAILABLE: bool = cfg!(all(feature = "kernel", target_os = "linux"));

/// The kernel's view of one TCP connection: TCP_INFO and the socket's
/// memory, from sock_diag, at the end (the sender: when everything sent was
/// acknowledged, before its FIN) and sampled during the run (maxima, and
/// `series`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KernelTcp {
    /// Congestion control of the socket.
    pub cc: String,
    /// What the handshake agreed (`tcpi_options`): SACK, timestamps, and
    /// the window scales (this end's send and receive shift; `None`: no
    /// window scaling).
    #[serde(default)]
    pub sack: bool,
    #[serde(default)]
    pub timestamps: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wscale: Option<(u8, u8)>,
    /// The TCP state at the last sample.
    pub state: String,
    pub samples: u64,
    /// Segments retransmitted (`tcpi_total_retrans`) and their bytes.
    pub retransmits: u64,
    pub bytes_retrans: u64,
    pub bytes_sent: u64,
    pub bytes_acked: u64,
    pub bytes_received: u64,
    pub data_segs_out: u64,
    pub data_segs_in: u64,
    /// Retransmissions the peer reported as duplicates (D-SACK): spurious.
    pub dsack_dups: u64,
    /// Reordering seen by the sender, out-of-order packets received.
    pub reord_seen: u64,
    pub rcv_ooopack: u64,
    /// Retransmission timeouts (`tcpi_total_rto`), the recoveries they
    /// started, and the time spent in them.
    pub rto_timeouts: u64,
    pub rto_recoveries: u64,
    pub rto_time_ms: u64,
    /// At the end: smoothed RTT and its variation, the lowest RTT, the RTO.
    pub rtt_ms: f64,
    pub rttvar_ms: f64,
    pub min_rtt_ms: f64,
    pub rto_ms: f64,
    /// Congestion window (segments) at the end and the highest sampled.
    pub cwnd: u32,
    pub cwnd_max: u32,
    /// Slow start threshold at the end (`None`: never set).
    pub ssthresh: Option<u32>,
    pub snd_mss: u32,
    pub rcv_mss: u32,
    pub reordering: u32,
    /// The kernel's delivery rate estimate at the end, and its highest
    /// sample, MiB/s.
    pub delivery_rate_mib_s: f64,
    pub delivery_rate_max_mib_s: f64,
    pub pacing_rate_mib_s: f64,
    /// Time sending, limited by the receive window, limited by the send
    /// buffer.
    pub busy_ms: f64,
    pub rwnd_limited_ms: f64,
    pub sndbuf_limited_ms: f64,
    /// The peer's window and this end's (bytes), at the end; highest
    /// sampled.
    pub snd_wnd: u32,
    pub rcv_wnd: u32,
    pub snd_wnd_max: u32,
    pub rcv_wnd_max: u32,
    /// Highest sampled: segments in flight (`tcpi_unacked`), bytes written
    /// but not yet sent, the socket's queued send memory and its send and
    /// receive buffers (autotuned).
    pub unacked_max: u32,
    pub notsent_max: u32,
    pub wmem_queued_max: u32,
    pub sndbuf_max: u32,
    pub rcvbuf_max: u32,
    pub rmem_alloc_max: u32,
    /// Samples: seconds since the start, cwnd, smoothed RTT (ms),
    /// retransmitted segments so far, segments in flight.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<[f64; 5]>,
}

#[cfg(all(feature = "kernel", target_os = "linux"))]
mod agent;
#[cfg(all(feature = "kernel", target_os = "linux"))]
mod diag;
#[cfg(all(feature = "kernel", target_os = "linux"))]
mod node;
#[cfg(all(feature = "kernel", target_os = "linux"))]
mod proto;

#[cfg(all(feature = "kernel", target_os = "linux"))]
pub use agent::{AgentArgs, run_agent};
#[cfg(all(feature = "kernel", target_os = "linux"))]
pub use node::{Session, run_node};

#[cfg(not(all(feature = "kernel", target_os = "linux")))]
pub use stub::{Session, run_node};

/// Without the feature: the same names, and an error for a kernel node
/// (the scenario check refuses one before this).
#[cfg(not(all(feature = "kernel", target_os = "linux")))]
mod stub {
    use std::{sync::Arc, time::Instant};

    use tokio::sync::{oneshot, watch};

    use crate::{
        carrier::NodeShared,
        router::{Meter, NodeOutcome, NodePlan},
    };

    /// Never made: this build has no kernel nodes.
    pub enum Session {}

    impl Session {
        pub async fn open(
            _node: usize,
            _plan: &NodePlan,
            _sample: std::time::Duration,
        ) -> anyhow::Result<Session> {
            anyhow::bail!(
                "this build has no kernel nodes: build with --features kernel (Linux only)"
            )
        }

        pub async fn open_at(
            _path: &std::path::Path,
            node: usize,
            plan: &NodePlan,
            sample: std::time::Duration,
        ) -> anyhow::Result<Session> {
            Self::open(node, plan, sample).await
        }
    }

    pub async fn run_node(
        session: Session,
        _node: Arc<NodeShared>,
        _plan: NodePlan,
        _t0: Instant,
        _meter: Meter,
        _stop: watch::Receiver<bool>,
        _done: oneshot::Sender<()>,
    ) -> NodeOutcome {
        match session {}
    }
}
