//! Neighbour queries: the records of the nodes closest to a node ID, from a
//! directory that has the option on, verified by the client like lookups.

mod common;

use std::{
    net::Ipv4Addr,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use common::*;
use golem_p2p::{
    Discovery, DiscoveryError, InMemorySigner, MemoryDiscovery, MultiDiscovery, NodeId,
    VerifiedRecord,
    directory::Options,
    discovery::MAX_NEIGHBOURS,
    iroh::SecretKey,
    record::{NodeRecord, RECORD_VERSION, sign_record, testing},
};

/// A signed record of a node with identities `ids` and one direct address.
async fn record(signer: &InMemorySigner, ids: &[NodeId]) -> VerifiedRecord {
    let key = SecretKey::generate();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let rec = NodeRecord {
        version: RECORD_VERSION,
        seq: now.as_micros() as u64,
        expires_at: now.as_secs() + 600,
        instance_id: [7; 16],
        endpoint_id: *key.public().as_bytes(),
        default_id: ids[0],
        identities: ids.to_vec(),
        relay_urls: vec![],
        direct_addrs: vec![(Ipv4Addr::LOCALHOST, 1).into()],
    };
    sign_record(&rec, &key, signer).await.unwrap()
}

/// `n` records of one identity each, published to `to`.
async fn publish_nodes(
    signer: &InMemorySigner,
    to: &dyn Discovery,
    n: usize,
) -> Vec<(NodeId, VerifiedRecord)> {
    let mut nodes = Vec::new();
    for _ in 0..n {
        let id = signer.generate();
        let rec = record(signer, &[id]).await;
        to.publish(&rec).await.unwrap();
        nodes.push((id, rec));
    }
    nodes
}

/// The expected answer, computed here: closest first by Hamming distance,
/// ties to the higher node ID, without `base`'s own record.
fn expected(base: NodeId, nodes: &[(NodeId, VerifiedRecord)], count: usize) -> Vec<VerifiedRecord> {
    let mut others: Vec<_> = nodes.iter().filter(|(id, _)| *id != base).collect();
    others.sort_by_key(|(id, _)| (base.hamming_distance(id), std::cmp::Reverse(*id)));
    others
        .into_iter()
        .take(count)
        .map(|(_, r)| r.clone())
        .collect()
}

/// `GET path` on a directory over plain HTTP/1.1: status and body.
async fn get_raw(dir: &url::Url, path: &str) -> (u16, Vec<u8>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let host = format!("{}:{}", dir.host_str().unwrap(), dir.port().unwrap());
    let mut stream = tokio::net::TcpStream::connect(&host).await.unwrap();
    let head = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let split = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("end of headers");
    let status = String::from_utf8_lossy(&response[..split])
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap();
    (status, response[split + 4..].to_vec())
}

/// A record list as the directory encodes it.
fn record_list<'a>(records: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut body = Vec::new();
    for rec in records {
        body.extend_from_slice(&(rec.len() as u32).to_be_bytes());
        body.extend_from_slice(rec);
    }
    body
}

fn count_records(mut body: &[u8]) -> usize {
    let mut n = 0;
    while !body.is_empty() {
        let len = u32::from_be_bytes(body[..4].try_into().unwrap()) as usize;
        body = &body[4 + len..];
        n += 1;
    }
    n
}

/// A fake directory answering every neighbours query with `body`.
async fn serve_neighbours(
    body: Vec<u8>,
) -> (golem_p2p::HttpDirectory, tokio::task::JoinHandle<()>) {
    let app = axum::Router::new().route(
        "/v1/neighbours/{id}",
        axum::routing::get(move || {
            let body = body.clone();
            async move { body }
        }),
    );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = golem_p2p::HttpDirectory::new(format!("http://{addr}/").parse().unwrap()).unwrap();
    (client, server)
}

/// Without the option the directory answers lookups as before, and the
/// neighbours route refuses with 403, which the client reports as
/// `Unsupported`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn neighbours_off_by_default() {
    with_timeout(60, async {
        let dir = TestDirectory::spawn().await;
        let client = dir.client();
        let signer = InMemorySigner::new();
        let nodes = publish_nodes(&signer, &client, 3).await;
        let (id, rec) = &nodes[0];
        assert_eq!(client.lookup(*id).await.unwrap().as_ref(), Some(rec));

        assert!(matches!(
            client.neighbours(*id, 8).await,
            Err(DiscoveryError::Unsupported)
        ));
        let (status, body) = get_raw(&dir.url, &format!("/v1/neighbours/{id}?count=8")).await;
        assert_eq!(status, 403);
        assert!(String::from_utf8_lossy(&body).contains("not enabled"));
    })
    .await;
}

/// With the option, the directory returns the closest records, closest
/// first, without the node's own record; the count is capped server-side.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn neighbours_closest_first() {
    with_timeout(60, async {
        let dir = TestDirectory::spawn_with(Options::default().neighbours(true)).await;
        let client = dir.client();
        let signer = InMemorySigner::new();
        let nodes = publish_nodes(&signer, &client, MAX_NEIGHBOURS + 6).await;
        let base = nodes[0].0;

        let found = client.neighbours(base, 5).await.unwrap();
        assert_eq!(found, expected(base, &nodes, 5));
        assert_eq!(found, dir.store.neighbours(&base, 5));

        // A node ID the directory does not hold has neighbours too.
        let stranger = signer.generate();
        let found = client.neighbours(stranger, 3).await.unwrap();
        assert_eq!(found, expected(stranger, &nodes, 3));

        // More than the cap: the client asks for the cap, the server
        // answers at most the cap whatever it is asked.
        let found = client.neighbours(base, 1000).await.unwrap();
        assert_eq!(found, expected(base, &nodes, MAX_NEIGHBOURS));
        let (status, body) = get_raw(&dir.url, &format!("/v1/neighbours/{base}?count=1000")).await;
        assert_eq!(status, 200);
        assert_eq!(count_records(&body), MAX_NEIGHBOURS);
        assert_eq!(
            count_records(&get_raw(&dir.url, &format!("/v1/neighbours/{base}")).await.1),
            MAX_NEIGHBOURS
        );
        assert!(client.neighbours(base, 0).await.unwrap().is_empty());

        // Invalid queries.
        assert_eq!(
            get_raw(&dir.url, "/v1/neighbours/0x1234?count=1").await.0,
            400
        );
        assert_eq!(
            get_raw(&dir.url, &format!("/v1/neighbours/{base}?count=x"))
                .await
                .0,
            400
        );
    })
    .await;
}

/// The client does not trust the answer: one record that does not verify
/// fails the query, as do more records than asked for and a malformed list.
/// Duplicates and the node's own record are dropped, and the order is the
/// client's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn neighbours_answer_is_verified() {
    with_timeout(60, async {
        let signer = InMemorySigner::new();
        let base = signer.generate();
        let own = record(&signer, &[base]).await;
        let mut nodes = Vec::new();
        for _ in 0..4 {
            let id = signer.generate();
            nodes.push((id, record(&signer, &[id]).await));
        }

        // A record whose identity signature belongs to another record.
        let (mut forged, esig, isigs) = testing::decode_raw(nodes[0].1.to_bytes());
        forged.default_id = nodes[1].0;
        forged.identities = vec![nodes[1].0];
        let isigs = isigs
            .iter()
            .map(|s| golem_p2p::Signature::from_slice(s).unwrap())
            .collect();
        let forged = testing::encode_raw(&forged, esig.try_into().unwrap(), isigs);
        let mut list: Vec<&[u8]> = nodes.iter().map(|(_, r)| r.to_bytes()).collect();
        list.push(&forged);
        let (evil, server) = serve_neighbours(record_list(list)).await;
        assert!(matches!(
            evil.neighbours(base, 8).await,
            Err(DiscoveryError::InvalidRecord(_))
        ));
        server.abort();

        // More records than asked for.
        let list = nodes.iter().map(|(_, r)| r.to_bytes());
        let (evil, server) = serve_neighbours(record_list(list)).await;
        assert!(matches!(
            evil.neighbours(base, 3).await,
            Err(DiscoveryError::Service(_))
        ));
        server.abort();

        // A length prefix beyond the body.
        let mut body = record_list([nodes[0].1.to_bytes()]);
        body.truncate(body.len() - 1);
        let (evil, server) = serve_neighbours(body).await;
        assert!(matches!(
            evil.neighbours(base, 8).await,
            Err(DiscoveryError::Service(_))
        ));
        server.abort();

        // Own record, a duplicate, the wrong order: cleaned up.
        let mut list: Vec<&[u8]> = nodes.iter().rev().map(|(_, r)| r.to_bytes()).collect();
        list.push(own.to_bytes());
        list.push(nodes[2].1.to_bytes());
        let (sloppy, server) = serve_neighbours(record_list(list)).await;
        assert_eq!(
            sloppy.neighbours(base, 8).await.unwrap(),
            expected(base, &nodes, 8)
        );
        server.abort();
    })
    .await;
}

/// Several services: the answers are merged and ordered again; services
/// without the query are skipped, and only if none has it the query is
/// `Unsupported`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn neighbours_from_several_services() {
    with_timeout(60, async {
        let signer = InMemorySigner::new();
        let off = TestDirectory::spawn().await;
        let on = TestDirectory::spawn_with(Options::default().neighbours(true)).await;
        let memory = MemoryDiscovery::new();
        let mut nodes = publish_nodes(&signer, &on.client(), 5).await;
        nodes.extend(publish_nodes(&signer, &memory, 5).await);
        publish_nodes(&signer, &off.client(), 5).await;
        let base = signer.generate();

        let multi = MultiDiscovery::new()
            .with(off.client())
            .with(on.client())
            .with(memory);
        assert_eq!(
            multi.neighbours(base, 6).await.unwrap(),
            expected(base, &nodes, 6)
        );
        let shared: Arc<dyn Discovery> = Arc::new(multi);
        assert_eq!(shared.neighbours(base, 100).await.unwrap().len(), 10);

        let none = MultiDiscovery::new().with(off.client());
        assert!(matches!(
            none.neighbours(base, 6).await,
            Err(DiscoveryError::Unsupported)
        ));
    })
    .await;
}

/// A node that closes withdraws its record: the directory no longer offers
/// it as a neighbour, and a lookup returns a record without addresses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closed_node_is_no_neighbour() {
    with_timeout(60, async {
        let net = TestNet::new(0).await;
        let signer = InMemorySigner::new();
        let (a, b, c) = (signer.generate(), signer.generate(), signer.generate());
        let direct = || NodeOpts::relays(&[], golem_p2p::TransportMode::DirectOnly);
        let ep_a = net
            .node(&signer, golem_p2p::Identities::new(a), direct())
            .await;
        let ep_b = net
            .node(&signer, golem_p2p::Identities::new(b), direct())
            .await;
        let ep_c = net
            .node(&signer, golem_p2p::Identities::new(c), direct())
            .await;

        let ids = |recs: Vec<VerifiedRecord>| -> Vec<NodeId> {
            let mut ids: Vec<_> = recs.iter().map(|r| r.default_id()).collect();
            ids.sort();
            ids
        };
        let mut both = vec![b, c];
        both.sort();
        assert_eq!(ids(net.discovery.neighbours(a, 8).await.unwrap()), both);
        assert!(
            net.discovery
                .lookup(b)
                .await
                .unwrap()
                .unwrap()
                .has_addresses()
        );

        ep_b.close().await;
        assert_eq!(ids(net.discovery.neighbours(a, 8).await.unwrap()), vec![c]);
        let left = net.discovery.lookup(b).await.unwrap().unwrap();
        assert!(!left.has_addresses());

        ep_a.close().await;
        ep_c.close().await;
    })
    .await;
}
