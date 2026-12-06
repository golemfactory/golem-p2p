//! A minimal HTTP directory of self-signed node records (feature `directory-server`).
//!
//! The directory stores records keyed by every identity they list, using the
//! same [`RecordStore`] rules as a node: only verified records are accepted,
//! newer sequence numbers replace older ones, and storage is bounded. Clients
//! verify every record they fetch, so the directory needs no trust. It can
//! withhold records, but it cannot forge, merge or redirect identities.
//!
//! Routes:
//! * `PUT /v1/records`: store a signed record (the request body).
//! * `GET /v1/records/0x<node id>`: the record listing the node ID.
//! * `GET /v1/neighbours/0x<node id>?count=<n>`: the records of the nodes
//!   closest to the node ID ([`RecordStore::neighbours`]), only if
//!   [`Options::neighbours`] is on, `403` otherwise.
//! * `GET /health`.
//!
//! The server speaks plain HTTP. Run it behind a TLS-terminating proxy in
//! production. TLS protects metadata and availability here, not record
//! integrity, which comes from the signatures.

use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, RawQuery, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, put},
};

use crate::{
    discovery::{MAX_NEIGHBOURS, encode_record_list},
    identity::NodeId,
    membership::MembershipPolicy,
    record::{MAX_RECORD_SIZE, VerifiedRecord},
    store::{InsertOutcome, RecordStore},
};

/// How a directory runs. The default: an open network, lookups by node ID
/// only.
#[derive(Debug, Clone, Default)]
pub struct Options {
    policy: Option<MembershipPolicy>,
    neighbours: bool,
}

impl Options {
    /// The directory of a closed network: records without a valid membership
    /// certificate of `policy`'s network are refused (`403`).
    pub fn policy(mut self, policy: MembershipPolicy) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Answers neighbour queries (`GET /v1/neighbours/0x<node id>`): the
    /// records of the nodes closest to a node ID, at most
    /// [`MAX_NEIGHBOURS`]. Off by default, because it lets anyone list the
    /// records the directory holds (by asking for the neighbours of random
    /// node IDs). When off, the route answers `403`.
    pub fn neighbours(mut self, on: bool) -> Self {
        self.neighbours = on;
        self
    }
}

#[derive(Clone)]
struct Dir {
    store: Arc<RecordStore>,
    policy: Option<Arc<MembershipPolicy>>,
    neighbours: bool,
}

/// Builds the directory's HTTP routes on top of `store`.
pub fn router(store: Arc<RecordStore>) -> Router {
    router_with_options(store, Options::default())
}

/// Like [`router`]; with a policy, the directory of a closed network:
/// records without a valid membership certificate are refused (`403`).
pub fn router_with_policy(store: Arc<RecordStore>, policy: Option<MembershipPolicy>) -> Router {
    router_with_options(
        store,
        Options {
            policy,
            neighbours: false,
        },
    )
}

/// Like [`router`], with [`Options`].
pub fn router_with_options(store: Arc<RecordStore>, options: Options) -> Router {
    Router::new()
        .route("/v1/records", put(put_record))
        .route("/v1/records/{node_id}", get(get_record))
        .route("/v1/neighbours/{node_id}", get(get_neighbours))
        .route("/health", get(|| async { "ok" }))
        .layer(DefaultBodyLimit::max(MAX_RECORD_SIZE))
        .with_state(Dir {
            store,
            policy: options.policy.map(Arc::new),
            neighbours: options.neighbours,
        })
}

/// Serves the directory on `listener` until the future is dropped.
///
/// Expired records are pruned once a minute.
pub async fn serve(
    listener: tokio::net::TcpListener,
    store: Arc<RecordStore>,
) -> std::io::Result<()> {
    serve_with_options(listener, store, Options::default()).await
}

/// Like [`serve`], refusing records without a valid membership certificate
/// of `policy`'s network, if given.
pub async fn serve_with_policy(
    listener: tokio::net::TcpListener,
    store: Arc<RecordStore>,
    policy: Option<MembershipPolicy>,
) -> std::io::Result<()> {
    let options = Options {
        policy,
        neighbours: false,
    };
    serve_with_options(listener, store, options).await
}

/// Like [`serve`], with [`Options`].
pub async fn serve_with_options(
    listener: tokio::net::TcpListener,
    store: Arc<RecordStore>,
    options: Options,
) -> std::io::Result<()> {
    let pruner = {
        let store = store.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            loop {
                tick.tick().await;
                store.prune();
            }
        })
    };
    let res = axum::serve(listener, router_with_options(store, options)).await;
    pruner.abort();
    res
}

async fn put_record(State(dir): State<Dir>, body: Bytes) -> Response {
    let rec = match VerifiedRecord::verify(&body) {
        Ok(rec) => rec,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    if let Some(p) = &dir.policy
        && let Err(e) = p.check_record(&rec, std::time::SystemTime::now())
    {
        return (StatusCode::FORBIDDEN, e.to_string()).into_response();
    }
    match dir.store.insert(&rec) {
        InsertOutcome::Updated | InsertOutcome::Unchanged => StatusCode::NO_CONTENT.into_response(),
        InsertOutcome::Stale => (StatusCode::CONFLICT, "a newer record is stored").into_response(),
        InsertOutcome::Expired => (StatusCode::BAD_REQUEST, "record expired").into_response(),
    }
}

async fn get_record(State(dir): State<Dir>, Path(node_id): Path<String>) -> Response {
    let Ok(id) = node_id.parse::<NodeId>() else {
        return (StatusCode::BAD_REQUEST, "invalid node id").into_response();
    };
    match dir.store.resolve(&id) {
        Some(rec) => (
            [(header::CONTENT_TYPE, "application/octet-stream")],
            rec.to_bytes().to_vec(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// `count` from the query string: at most [`MAX_NEIGHBOURS`], which is also
/// the default.
fn neighbours_count(query: Option<&str>) -> Result<usize, &'static str> {
    let count = query
        .unwrap_or_default()
        .split('&')
        .find_map(|pair| pair.strip_prefix("count="));
    match count {
        None => Ok(MAX_NEIGHBOURS),
        Some(n) => n
            .parse::<usize>()
            .map(|n| n.min(MAX_NEIGHBOURS))
            .map_err(|_| "invalid count"),
    }
}

async fn get_neighbours(
    State(dir): State<Dir>,
    Path(node_id): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    if !dir.neighbours {
        return (
            StatusCode::FORBIDDEN,
            "neighbours query not enabled on this directory",
        )
            .into_response();
    }
    let Ok(id) = node_id.parse::<NodeId>() else {
        return (StatusCode::BAD_REQUEST, "invalid node id").into_response();
    };
    let count = match neighbours_count(query.as_deref()) {
        Ok(count) => count,
        Err(e) => return (StatusCode::BAD_REQUEST, e).into_response(),
    };
    let records = dir.store.neighbours(&id, count);
    (
        [(header::CONTENT_TYPE, "application/octet-stream")],
        encode_record_list(&records),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbours_count_is_bounded() {
        assert_eq!(neighbours_count(None), Ok(MAX_NEIGHBOURS));
        assert_eq!(neighbours_count(Some("count=5")), Ok(5));
        assert_eq!(neighbours_count(Some("x=1&count=0")), Ok(0));
        assert_eq!(neighbours_count(Some("count=100000")), Ok(MAX_NEIGHBOURS));
        assert!(neighbours_count(Some("count=-1")).is_err());
        assert!(neighbours_count(Some("count=")).is_err());
    }
}
