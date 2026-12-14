//! golem-p2p endpoints on the simulated network: connecting by node ID,
//! exchanging data, round-trip time under delay, transfers under loss, and
//! that every packet went through the simulated links.

use std::time::{Duration, Instant};

use golem_p2p::{Endpoint, PathKind};
use golem_p2p_sim::{
    SimNet, SimNode,
    bulk::{self, Meter, Writes},
    gns::{
        self,
        core::{DropReason, LinkOverrides, Rate, Selector},
    },
    stats::{QuicStats, SimSummary},
    topology,
};

/// Answers every request with its bytes reversed.
fn serve_reverse(ep: &Endpoint) {
    let ep = ep.clone();
    tokio::spawn(async move {
        while let Some(mut incoming) = ep.accept().await {
            tokio::spawn(async move {
                let mut req = incoming.read_request(4 << 20).await?;
                req.reverse();
                incoming.respond(&req).await?;
                anyhow::Ok(())
            });
        }
    });
}

fn pattern(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

async fn exchange(from: &SimNode, to: &SimNode, n: usize) -> anyhow::Result<()> {
    let data = pattern(n, from.addr().port() as u8 ^ to.host().len() as u8);
    let mut answer = from.endpoint().request(to.node_id(), &data).await?;
    answer.reverse();
    anyhow::ensure!(
        answer == data,
        "{} -> {}: wrong answer",
        from.host(),
        to.host()
    );
    Ok(())
}

fn sim(topo: gns::core::Topology) -> SimNet {
    SimNet::start(topo, gns::RtConfig::default()).expect("simulator")
}

fn link(delay_ms: u64) -> LinkOverrides {
    LinkOverrides::default().delay(Duration::from_millis(delay_ms))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_endpoints_connect_and_exchange_data() -> anyhow::Result<()> {
    let sim = sim(topology::two_hosts(link(1).rate(Rate::gbit(1)))?);
    let a = sim.node("a").bind().await?;
    let b = sim.node("b").bind().await?;
    assert_eq!(sim.registry().len(), 2);
    serve_reverse(a.endpoint());
    serve_reverse(b.endpoint());

    exchange(&a, &b, 1000).await?;
    exchange(&b, &a, 300_000).await?;
    exchange(&a, &b, 3 << 20).await?;

    let conn = a.endpoint().connect(b.node_id()).await?;
    assert_eq!(conn.path(), PathKind::Direct);
    assert_eq!(conn.peer().default_id(), b.node_id());
    // The record carries no address: the peer was dialed at the address its
    // endpoint ID is registered at.
    assert!(!b.endpoint().local_record().has_addresses());

    a.endpoint().close().await;
    b.endpoint().close().await;
    let snap = sim.shutdown(Duration::from_secs(2));
    assert_eq!(gns::overload_drops(&snap), 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eight_endpoints_all_pairs() -> anyhow::Result<()> {
    let sim = sim(topology::star(8, link(2).rate(Rate::gbit(1)))?);
    let mut nodes = Vec::new();
    for i in 1..=8 {
        nodes.push(sim.node(&format!("h{i}")).bind().await?);
    }
    for n in &nodes {
        serve_reverse(n.endpoint());
    }
    let mut tasks = Vec::new();
    for (i, from) in nodes.iter().enumerate() {
        for (j, to) in nodes.iter().enumerate() {
            if i != j {
                let (from, to) = (from.clone(), to.clone());
                tasks.push(tokio::spawn(
                    async move { exchange(&from, &to, 20_000).await },
                ));
            }
        }
    }
    for t in tasks {
        t.await??;
    }
    for n in &nodes {
        // A connection to each of the 7 others (two to some: both ends
        // dialed at the same time), all over the simulated network.
        let conns = n.endpoint().connections();
        let peers: std::collections::HashSet<_> =
            conns.iter().map(|c| c.peer().default_id()).collect();
        assert_eq!(peers.len(), 7, "{}", n.host());
        assert!(conns.iter().all(|c| c.path() == PathKind::Direct));
    }
    for n in &nodes {
        n.endpoint().close().await;
    }
    let s = SimSummary::of(&sim.shutdown(Duration::from_secs(2)));
    assert!(s.is_valid());
    // 8 access links, both directions.
    assert_eq!(s.directions.len(), 16);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn round_trip_time_matches_the_link_delay() -> anyhow::Result<()> {
    // 18 ms each way, no rate limit: no queueing, RTT 36 ms.
    let sim = sim(topology::two_hosts(link(18))?);
    let a = sim.node("a").bind().await?;
    let b = sim.node("b").bind().await?;
    let meter = Meter::new(1);
    tokio::spawn(bulk::serve(b.endpoint().clone(), meter.clone()));

    for _ in 0..3 {
        bulk::ping(a.endpoint(), b.node_id()).await?;
    }
    let mut rtts = Vec::new();
    for _ in 0..5 {
        rtts.push(bulk::ping(a.endpoint(), b.node_id()).await?);
    }
    rtts.sort();
    let min = rtts[0].as_secs_f64() * 1e3;
    assert!(
        (36.0..44.0).contains(&min),
        "application round trip {min:.2} ms"
    );

    let until = Instant::now() + Duration::from_secs(1);
    let sent = bulk::upload(
        a.endpoint().clone(),
        b.node_id(),
        0,
        until,
        Writes::default(),
    )
    .await?;
    assert_eq!(meter.total(), sent);
    let conn = a.endpoint().connect(b.node_id()).await?;
    let q = QuicStats::of(conn.iroh_connection());
    assert!(
        (36.0..44.0).contains(&q.rtt_ms),
        "QUIC round trip {:.2} ms after a transfer",
        q.rtt_ms
    );
    assert!(q.sent_packets > 100);

    a.endpoint().close().await;
    b.endpoint().close().await;
    let s = SimSummary::of(&sim.shutdown(Duration::from_secs(2)));
    let d = s.direction("a->b").expect("a->b");
    // The modelled one-way delay is the configured one.
    assert_eq!(d.delay.min, 18_000_000);
    assert!(s.is_valid());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transfers_survive_loss() -> anyhow::Result<()> {
    // 3 % loss each way.
    let lossy = link(5).loss(Selector::bernoulli(0.03));
    let sim = sim(topology::two_hosts(lossy)?);
    let a = sim.node("a").bind().await?;
    let b = sim.node("b").bind().await?;
    // One accept loop per endpoint: b answers the exchanges, a takes the
    // bulk upload. Two loops on one endpoint would race for each stream.
    serve_reverse(b.endpoint());
    let meter = Meter::new(1);
    tokio::spawn(bulk::serve(a.endpoint().clone(), meter.clone()));

    exchange(&a, &b, 2 << 20).await?;
    let until = Instant::now() + Duration::from_millis(1500);
    let sent = bulk::upload(
        b.endpoint().clone(),
        a.node_id(),
        0,
        until,
        Writes::default(),
    )
    .await?;
    assert!(sent > 0);
    exchange(&a, &b, 100_000).await?;

    let conn = a.endpoint().connect(b.node_id()).await?;
    let q = QuicStats::of(conn.iroh_connection());
    assert!(q.lost_packets > 0, "{q:?}");
    a.endpoint().close().await;
    b.endpoint().close().await;
    let s = SimSummary::of(&sim.shutdown(Duration::from_secs(2)));
    assert!(s.link_drops(DropReason::Loss) > 0);
    assert!(s.is_valid());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_packets_go_through_the_simulated_links() -> anyhow::Result<()> {
    let sim = sim(topology::two_hosts(link(2).rate(Rate::gbit(1)))?);
    let a = sim.node("a").bind().await?;
    let b = sim.node("b").bind().await?;
    let meter = Meter::new(1);
    tokio::spawn(bulk::serve(b.endpoint().clone(), meter.clone()));
    let until = Instant::now() + Duration::from_millis(500);
    let sent = bulk::upload(
        a.endpoint().clone(),
        b.node_id(),
        0,
        until,
        Writes::default(),
    )
    .await?;
    assert!(sent > 1 << 20);

    let conn = a.endpoint().connect(b.node_id()).await?;
    let q = QuicStats::of(conn.iroh_connection());
    let endpoints = [a.endpoint().clone(), b.endpoint().clone()];
    // iroh sent and received nothing over UDP sockets or relays...
    for ep in &endpoints {
        let m = &ep.iroh().metrics().socket;
        assert_eq!(
            m.send_ipv4.get() + m.send_ipv6.get() + m.send_relay.get(),
            0
        );
        assert_eq!(
            m.recv_data_ipv4.get() + m.recv_data_ipv6.get() + m.recv_data_relay.get(),
            0
        );
        assert!(m.recv_data_custom.get() > 0);
    }
    let custom_rx_b = b.endpoint().iroh().metrics().socket.recv_data_custom.get();
    assert!(custom_rx_b >= sent, "{custom_rx_b} < {sent}");
    for ep in &endpoints {
        ep.close().await;
    }
    let snap = sim.shutdown(Duration::from_secs(2));
    let s = SimSummary::of(&snap);
    let (ab, ba) = (
        s.direction("a->b").expect("a->b"),
        s.direction("b->a").expect("b->a"),
    );
    let sock = |host: &str| {
        let v: Vec<_> = snap.sockets.iter().filter(|x| x.host == host).collect();
        assert_eq!(v.len(), 1, "one socket on {host}");
        v[0].stats.clone()
    };
    let (sa, sb) = (sock("a"), sock("b"));
    // ...and every datagram a socket sent entered the link, and every one the
    // link delivered reached the other socket.
    assert_eq!(sa.tx_packets, ab.offered_packets);
    assert_eq!(sb.tx_packets, ba.offered_packets);
    assert_eq!(ab.delivered_packets, sb.rx_packets + sb.drops.total());
    assert_eq!(ba.delivered_packets, sa.rx_packets + sa.drops.total());
    assert!(ab.drops.is_empty() && ba.drops.is_empty());
    // The QUIC connection's datagrams are among them (iroh sent them all).
    assert!(q.udp_tx_datagrams > 0 && q.udp_tx_datagrams <= sa.tx_packets);
    assert!(ab.delivered_bytes > sent);
    assert!(s.is_valid());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn download_with_a_stalled_reader() -> anyhow::Result<()> {
    let sim = sim(topology::two_hosts(link(5).rate(Rate::gbit(1)))?);
    let a = sim.node("a").bind().await?;
    let b = sim.node("b").bind().await?;
    let meter = Meter::new(1);
    tokio::spawn(bulk::serve(b.endpoint().clone(), meter.clone()));
    let start = Instant::now();
    // The client stops reading from 0.3 s to 0.8 s: the stream window fills
    // and the server waits, then the transfer goes on.
    meter.stall(
        start + Duration::from_millis(300),
        Duration::from_millis(500),
    );
    let until = start + Duration::from_millis(1200);
    let dl = tokio::spawn(bulk::download(
        a.endpoint().clone(),
        b.node_id(),
        0,
        until,
        Writes {
            chunk: 64 << 10,
            heap: true,
        },
        meter.clone(),
    ));
    tokio::time::sleep_until((start + Duration::from_millis(400)).into()).await;
    let at_stall = meter.total();
    tokio::time::sleep_until((start + Duration::from_millis(750)).into()).await;
    assert_eq!(meter.total(), at_stall, "read during the stall");
    let got = dl.await??;
    assert!(got > at_stall && got == meter.total());
    a.endpoint().close().await;
    b.endpoint().close().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closed_endpoint_leaves_the_registry() -> anyhow::Result<()> {
    let sim = sim(topology::two_hosts(link(1))?);
    let a = sim.node("a").bind().await?;
    let b = sim.node("b").bind().await?;
    assert_eq!(sim.registry().len(), 2);
    b.endpoint().close().await;
    drop(b);
    let deadline = Instant::now() + Duration::from_secs(5);
    while sim.registry().len() != 1 {
        assert!(
            Instant::now() < deadline,
            "registry still holds the endpoint"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The port is free again.
    let b2 = sim.node("b").bind().await?;
    serve_reverse(b2.endpoint());
    exchange(&a, &b2, 1000).await?;
    a.endpoint().close().await;
    b2.endpoint().close().await;
    Ok(())
}
