//! Two golem-p2p nodes on a simulated 1 Gbit/s link with 18 ms one-way
//! delay: one sends a request by node ID, the other answers. Prints the
//! round trip, the path and what the simulated link carried.
//!
//!     cargo run -p golem-p2p-sim --example two_nodes

use std::time::{Duration, Instant};

use golem_p2p_sim::{
    SimNet,
    gns::{
        self,
        core::{LinkOverrides, QueueLimit, Rate},
    },
    topology,
};

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    // The network: hosts `a` and `b`, one link, the same in both directions.
    let link = LinkOverrides::default()
        .delay(Duration::from_millis(18))
        .rate(Rate::gbit(1))
        .queue(QueueLimit::Bytes(4 << 20));
    let sim = SimNet::start(topology::two_hosts(link)?, gns::RtConfig::default())?;

    // One endpoint on each host. They share the simulator's discovery, so
    // each can dial the other by node ID.
    let a = sim.node("a").bind().await?;
    let b = sim.node("b").bind().await?;

    // `b` answers every request with its length.
    let server = b.endpoint().clone();
    tokio::spawn(async move {
        while let Some(mut incoming) = server.accept().await {
            let request = incoming.read_request(1 << 20).await?;
            incoming
                .respond(&(request.len() as u64).to_le_bytes())
                .await?;
        }
        anyhow::Ok(())
    });

    // The first request includes the QUIC and golem-p2p handshakes.
    for i in 0..3 {
        let t = Instant::now();
        let answer = a.endpoint().request(b.node_id(), &[7; 1000]).await?;
        println!(
            "request {i}: {:.1} ms, answer {}",
            t.elapsed().as_secs_f64() * 1e3,
            u64::from_le_bytes(answer.as_slice().try_into()?)
        );
    }
    let conn = a.endpoint().connect(b.node_id()).await?;
    println!("path: {:?}", conn.path());

    a.endpoint().close().await;
    b.endpoint().close().await;
    let summary = golem_p2p_sim::stats::SimSummary::of(&sim.shutdown(Duration::from_secs(1)));
    print!("{}", summary.describe());
    Ok(())
}
