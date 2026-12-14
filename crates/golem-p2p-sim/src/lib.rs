//! golem-p2p endpoints on a simulated network, all in one process.
//!
//! The network is [global-net-simulator](https://github.com/scx1332/global-net-simulator)
//! (`gns`): hosts, routers and links with rate, queue, delay, jitter, loss
//! and MTU, run in real time on the simulator's own worker threads. Every
//! golem-p2p endpoint is bound on one host of the simulated network and
//! carries its QUIC packets over a simulated UDP socket instead of the
//! operating system's ([`golem_p2p::Builder::custom_transport`], feature
//! `custom-transport`). Endpoints find each other by node ID through a shared
//! in-memory discovery and dial each other at the simulated address their
//! endpoint ID is registered at; there is no directory and no relay.
//!
//! ```no_run
//! use std::time::Duration;
//!
//! use golem_p2p_sim::{SimNet, gns, topology};
//! use gns::core::{LinkOverrides, Rate};
//!
//! # async fn example() -> anyhow::Result<()> {
//! // Two hosts, 18 ms each way, 1 Gbit/s.
//! let link = LinkOverrides::default()
//!     .delay(Duration::from_millis(18))
//!     .rate(Rate::gbit(1));
//! let sim = SimNet::start(topology::two_hosts(link)?, gns::RtConfig::default())?;
//! let a = sim.node("a").bind().await?;
//! let b = sim.node("b").bind().await?;
//! let conn = a.endpoint().connect(b.node_id()).await?;
//! # drop(conn);
//! # Ok(()) }
//! ```
//!
//! Threads: the simulator runs on its own worker threads (`RtConfig::workers`,
//! 2 by default); the endpoints run on the tokio runtime they are bound in.
//! Several endpoints can share one runtime, or each can be bound in its own
//! ([`NodeBuilder::runtime`]).
//!
//! See `docs/simulated-network.md` in the repository for how to write tests
//! with it, measurements and limits.

#![forbid(unsafe_code)]

pub mod bulk;
pub mod stats;
pub mod topology;
pub mod transport;

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use anyhow::{Context as _, anyhow};
use golem_p2p::{
    Builder, Endpoint, Identities, InMemorySigner, MemoryDiscovery, NodeId, TransportTuning,
};
use tokio::runtime::Handle;

pub use gns;
pub use golem_p2p;

use crate::transport::{GnsProvider, Registry};

/// Port the endpoints bind on their host unless told otherwise.
pub const DEFAULT_PORT: u16 = 4433;

/// A running simulated network and the golem-p2p endpoints on it.
///
/// Dropping it stops the simulator; endpoints still bound then lose all
/// traffic. Close the endpoints first.
pub struct SimNet {
    net: Arc<gns::Network>,
    registry: Registry,
    discovery: MemoryDiscovery,
    signer: InMemorySigner,
}

impl std::fmt::Debug for SimNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimNet")
            .field("hosts", &self.net.topology().nodes.len())
            .field("links", &self.net.topology().links.len())
            .field("endpoints", &self.registry.len())
            .finish()
    }
}

impl SimNet {
    /// Starts the simulator's worker threads for `topology`.
    pub fn start(topology: gns::core::Topology, config: gns::RtConfig) -> anyhow::Result<Self> {
        let net = gns::Network::start(topology, config).context("starting the simulator")?;
        Ok(Self {
            net: Arc::new(net),
            registry: Registry::default(),
            discovery: MemoryDiscovery::new(),
            signer: InMemorySigner::new(),
        })
    }

    /// The simulated network.
    pub fn network(&self) -> &gns::Network {
        &self.net
    }

    /// Endpoint IDs and their simulated addresses.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// The discovery service all endpoints share.
    pub fn discovery(&self) -> &MemoryDiscovery {
        &self.discovery
    }

    /// The signer holding every endpoint's identity.
    pub fn signer(&self) -> &InMemorySigner {
        &self.signer
    }

    /// Starts building an endpoint on `host`.
    pub fn node(&self, host: &str) -> NodeBuilder<'_> {
        NodeBuilder {
            sim: self,
            host: host.to_string(),
            port: DEFAULT_PORT,
            tuning: TransportTuning::default(),
            recv_buffer: None,
            runtime: None,
            configure: None,
        }
    }

    /// All counters of the simulator (links, nodes, sockets).
    pub fn snapshot(&self) -> gns::core::Snapshot {
        self.net.snapshot()
    }

    /// Summary of the simulator's counters, see [`stats::SimSummary`].
    pub fn summary(&self) -> stats::SimSummary {
        stats::SimSummary::of(&self.net.snapshot())
    }

    /// Waits until no packet is queued or in flight anywhere (at most
    /// `timeout`), stops the simulator and returns its final counters.
    pub fn shutdown(self, timeout: std::time::Duration) -> gns::core::Snapshot {
        self.net.wait_idle(timeout);
        match Arc::try_unwrap(self.net) {
            Ok(net) => net.shutdown(),
            Err(net) => net.snapshot(),
        }
    }
}

/// Builds a golem-p2p endpoint on a host of a [`SimNet`].
pub struct NodeBuilder<'a> {
    sim: &'a SimNet,
    host: String,
    port: u16,
    tuning: TransportTuning,
    recv_buffer: Option<usize>,
    runtime: Option<Handle>,
    configure: Option<Box<dyn FnOnce(Builder) -> Builder + Send>>,
}

impl std::fmt::Debug for NodeBuilder<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeBuilder")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tuning", &self.tuning)
            .finish_non_exhaustive()
    }
}

impl NodeBuilder<'_> {
    /// The port to bind on the host. Default [`DEFAULT_PORT`]; each endpoint
    /// on the same host needs its own.
    pub fn port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// QUIC flow-control and congestion settings of the endpoint.
    pub fn tuning(mut self, tuning: TransportTuning) -> Self {
        self.tuning = tuning;
        self
    }

    /// Receive buffer of the endpoint's simulated socket, payload bytes
    /// (default [`gns::DEFAULT_RECV_BUFFER`], 4 MiB). Datagrams that do not
    /// fit are dropped and counted as `rx_buffer_full`, as by a kernel.
    pub fn recv_buffer(mut self, bytes: usize) -> Self {
        self.recv_buffer = Some(bytes);
        self
    }

    /// Binds the endpoint in this runtime, so that its tasks (golem-p2p's,
    /// iroh's and QUIC's) run there. Default: the runtime `bind` is called
    /// in.
    pub fn runtime(mut self, rt: Handle) -> Self {
        self.runtime = Some(rt);
        self
    }

    /// Changes the golem-p2p builder before it binds (timeouts, more
    /// identities, ...). The transport, discovery and tuning are set already.
    pub fn configure(mut self, f: impl FnOnce(Builder) -> Builder + Send + 'static) -> Self {
        self.configure = Some(Box::new(f));
        self
    }

    /// Binds the endpoint and publishes its record to the shared discovery.
    pub async fn bind(self) -> anyhow::Result<SimNode> {
        let sim = self.sim;
        let topo = sim.net.topology();
        let node = topo
            .node_id(&self.host)
            .ok_or_else(|| anyhow!("no host '{}' in the topology", self.host))?;
        let ips: Vec<IpAddr> = topo.node_addrs(node).collect();
        let ip = ips
            .iter()
            .find(|a| a.is_ipv4())
            .or(ips.first())
            .copied()
            .ok_or_else(|| anyhow!("host '{}' has no address", self.host))?;
        let local = SocketAddr::new(ip, self.port);
        let id = sim.signer.generate();
        let provider = GnsProvider::new(
            &sim.net,
            sim.registry.clone(),
            &self.host,
            local,
            self.recv_buffer,
        );
        let mut b = Endpoint::builder(sim.signer.clone(), Identities::new(id))
            .discovery(sim.discovery.clone())
            .transport_tuning(self.tuning)
            .custom_transport(provider);
        if let Some(f) = self.configure {
            b = f(b);
        }
        let runtime = self.runtime.unwrap_or_else(Handle::current);
        let endpoint = runtime
            .spawn(b.bind())
            .await
            .context("binding task")?
            .with_context(|| format!("binding an endpoint on '{}'", self.host))?;
        Ok(SimNode {
            endpoint,
            host: self.host,
            addr: local,
            runtime,
        })
    }
}

/// A golem-p2p endpoint bound on a host of the simulated network.
#[derive(Debug, Clone)]
pub struct SimNode {
    endpoint: Endpoint,
    host: String,
    addr: SocketAddr,
    runtime: Handle,
}

impl SimNode {
    /// The golem-p2p endpoint.
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// The endpoint's default identity.
    pub fn node_id(&self) -> NodeId {
        self.endpoint.node_id()
    }

    /// The simulated host.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The simulated socket address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The runtime the endpoint was bound in.
    pub fn runtime(&self) -> &Handle {
        &self.runtime
    }

    /// Spawns `fut` on the endpoint's runtime.
    pub fn spawn<F>(&self, fut: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.runtime.spawn(fut)
    }
}
