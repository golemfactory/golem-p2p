//! Both ends in one process, over an in-memory pipe instead of golem-p2p:
//! the same queues, framing and poll loop, without the network. With a
//! delay, every chunk of the byte stream is held for that long in each
//! direction (no bandwidth limit).

use std::{sync::Arc, time::Duration};

use tokio::{
    io::AsyncRead,
    sync::{oneshot, watch},
    task::JoinHandle,
};

use crate::{
    link::{self, Queue},
    report::{CpuMeter, SideResult},
    spec::RunSpec,
    stack::{self, Role},
};

/// How long a local run may take beyond its duration.
const GRACE: Duration = Duration::from_secs(30);

pub struct LocalRun {
    pub dialer: SideResult,
    pub listener: SideResult,
    pub cpu: Option<crate::report::Cpu>,
}

/// One direction of the pipe: framed packets from `out` to `inq`.
fn pipe(
    out: Arc<Queue>,
    inq: Arc<Queue>,
    delay: Duration,
    size: usize,
    mtu: usize,
) -> Vec<JoinHandle<()>> {
    let (r, w) = tokio::io::simplex(size);
    let mut tasks = vec![spawn_io(link::write_frames(out, w))];
    let r: Box<dyn AsyncRead + Unpin + Send> = if delay.is_zero() {
        Box::new(r)
    } else {
        let (r2, w2) = tokio::io::simplex(size);
        tasks.push(spawn_io(link::delay_line(r, w2, delay)));
        Box::new(r2)
    };
    tasks.push(spawn_io(link::read_frames(inq, r, mtu)));
    tasks
}

fn spawn_io(f: impl Future<Output = std::io::Result<()>> + Send + 'static) -> JoinHandle<()> {
    tokio::spawn(async move {
        if let Err(e) = f.await {
            tracing::debug!("pipe: {e}");
        }
    })
}

/// Runs `spec` with both ends in this process, `delay` one way, over pipes
/// that hold `pipe_size` bytes each.
pub async fn run(spec: RunSpec, delay: Duration, pipe_size: usize) -> LocalRun {
    let q = spec.tcp.queue;
    let (a_out, a_in, b_out, b_in) = (Queue::new(q), Queue::new(q), Queue::new(q), Queue::new(q));
    let mut tasks = pipe(a_out.clone(), b_in.clone(), delay, pipe_size, spec.tcp.mtu);
    tasks.extend(pipe(
        b_out.clone(),
        a_in.clone(),
        delay,
        pipe_size,
        spec.tcp.mtu,
    ));

    let cpu = CpuMeter::start();
    let (stop_tx, stop_rx) = watch::channel(false);
    let (a_done, a_done_rx) = oneshot::channel();
    let (b_done, b_done_rx) = oneshot::channel();
    let a = tokio::spawn(stack::run(
        Role::Dialer,
        spec.clone(),
        a_out,
        a_in,
        a_done,
        stop_rx.clone(),
    ));
    let b = tokio::spawn(stack::run(
        Role::Listener,
        spec.clone(),
        b_out,
        b_in,
        b_done,
        stop_rx,
    ));
    let both = async { (a_done_rx.await.ok(), b_done_rx.await.ok()) };
    let (a_snap, b_snap) = tokio::time::timeout(spec.duration() + GRACE, both)
        .await
        .unwrap_or((None, None));
    let cpu = cpu.read();
    let _ = stop_tx.send(true);
    let a_final = a.await.unwrap_or_default();
    let b_final = b.await.unwrap_or_default();
    for t in tasks {
        t.abort();
    }
    let (dialer, listener) = match (a_snap, b_snap) {
        (Some(a), Some(b)) => (a, b),
        _ => (timed_out(a_final), timed_out(b_final)),
    };
    LocalRun {
        dialer,
        listener,
        cpu,
    }
}

fn timed_out(mut r: SideResult) -> SideResult {
    if r.error.is_none() && !r.complete() {
        r.error = Some("run did not complete in time".into());
    }
    r
}
