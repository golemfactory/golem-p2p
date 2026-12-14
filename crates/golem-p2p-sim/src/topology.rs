//! Ready-made topologies, and loading the simulator's TOML files.
//!
//! Any [`gns::core::Topology`] works with [`SimNet`](crate::SimNet); these
//! cover the common cases. Link parameters are given as
//! [`LinkOverrides`]: unset fields keep the simulator's defaults (no delay,
//! unlimited rate, a 1000-packet queue, MTU 1500, no loss).

use std::{net::IpAddr, path::Path, time::Duration};

use anyhow::Context as _;
use gns::core::{LinkOverrides, Rate, Topology, TopologyBuilder};

/// Hosts `a` (10.0.0.1) and `b` (10.0.0.2) on one link with `link` in both
/// directions.
pub fn two_hosts(link: LinkOverrides) -> anyhow::Result<Topology> {
    let mut b = TopologyBuilder::new();
    b.host("a").ip(ip("10.0.0.1"));
    b.host("b").ip(ip("10.0.0.2"));
    b.link("a", "b").params(link);
    Ok(b.build()?)
}

/// Hosts `h1` ... `hN` (10.0.1.1 ...) each on its own `access` link to one
/// router, `r`.
pub fn star(hosts: usize, access: LinkOverrides) -> anyhow::Result<Topology> {
    anyhow::ensure!((1..=250).contains(&hosts), "1 to 250 hosts");
    let mut b = TopologyBuilder::new();
    b.router("r");
    for i in 1..=hosts {
        let name = format!("h{i}");
        b.host(&name).ip(ip(&format!("10.0.1.{i}")));
        b.link(&name, "r").params(access.clone());
    }
    Ok(b.build()?)
}

/// Clients `c1` ... (10.1.0.x) behind router `site-a`, servers `s1` ...
/// (10.2.0.x) behind router `site-b`, and one `bottleneck` link between
/// the two routers (directions `site-a->site-b` and `site-b->site-a`).
/// Access links are fast and short ([`fast_access`]) unless given.
pub fn dumbbell(
    clients: usize,
    servers: usize,
    bottleneck: LinkOverrides,
    access: Option<LinkOverrides>,
) -> anyhow::Result<Topology> {
    anyhow::ensure!(
        (1..=250).contains(&clients) && (1..=250).contains(&servers),
        "1 to 250 clients and servers"
    );
    let access = access.unwrap_or_else(fast_access);
    let mut b = TopologyBuilder::new();
    b.router("site-a");
    b.router("site-b");
    for i in 1..=clients {
        let name = format!("c{i}");
        b.host(&name).ip(ip(&format!("10.1.0.{i}")));
        b.link(&name, "site-a").params(access.clone());
    }
    for i in 1..=servers {
        let name = format!("s{i}");
        b.host(&name).ip(ip(&format!("10.2.0.{i}")));
        b.link("site-b", &name).params(access.clone());
    }
    b.link("site-a", "site-b").params(bottleneck);
    Ok(b.build()?)
}

/// An access link that never limits: 10 Gbit/s, 50 us, default queue.
pub fn fast_access() -> LinkOverrides {
    LinkOverrides::default()
        .rate(Rate::gbit(10))
        .delay(Duration::from_micros(50))
}

/// Loads a topology from the simulator's TOML format (see the simulator's
/// `README.md` and `examples/`). Traffic flows defined in the file are
/// ignored.
pub fn load(path: &Path) -> anyhow::Result<Topology> {
    let config = gns::core::load_config(path)
        .with_context(|| format!("loading topology {}", path.display()))?;
    Ok(config.build()?)
}

/// Parses a topology in the simulator's TOML format.
pub fn parse(toml: &str) -> anyhow::Result<Topology> {
    Ok(gns::core::parse_config(toml)?.build()?)
}

fn ip(s: &str) -> IpAddr {
    s.parse().expect("valid address")
}
