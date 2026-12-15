//! The baseline: the workload's bytes written straight to golem-p2p
//! streams, one stream per connection, no smoltcp.

use std::time::Instant;

use golem_p2p::{RecvStream, SendStream};

use crate::{
    report::{ConnSide, SideResult, secs},
    spec::{self, RunSpec},
};

const CHUNK: usize = 64 * 1024;

static ZEROS: [u8; CHUNK] = [0; CHUNK];

/// Runs this end's half of the workload on `streams` (index, send, receive
/// halves): sends on all of them if `sends`, else sinks them. `clock` is the
/// start of the run at this end.
pub async fn run(
    spec: &RunSpec,
    streams: Vec<(usize, SendStream, RecvStream)>,
    sends: bool,
    clock: Instant,
) -> SideResult {
    let tasks: Vec<_> = streams
        .into_iter()
        .map(|(index, s, r)| {
            let spec = spec.clone();
            tokio::spawn(async move {
                let mut side = ConnSide {
                    index,
                    ..ConnSide::default()
                };
                let res = if sends {
                    send(&spec, s, &mut side, clock).await
                } else {
                    drop(s);
                    sink(&spec, r, &mut side, clock).await
                };
                side.done = res.is_ok();
                side.error = res.err();
                side
            })
        })
        .collect();
    let mut conns = Vec::new();
    for t in tasks {
        conns.push(t.await.unwrap_or_default());
    }
    SideResult {
        conns,
        ..SideResult::default()
    }
}

async fn send(
    spec: &RunSpec,
    mut s: SendStream,
    side: &mut ConnSide,
    clock: Instant,
) -> Result<(), String> {
    let start = Instant::now();
    side.first_s = Some(secs(start - clock));
    let deadline = start + spec.duration();
    let mut remaining = spec.amount_of(side.index);
    let mut buf = vec![0u8; CHUNK];
    while remaining > 0 && Instant::now() < deadline {
        let n = CHUNK.min(remaining.try_into().unwrap_or(usize::MAX));
        let data = if spec.verify {
            spec::fill(&mut buf[..n], side.bytes);
            &buf[..n]
        } else {
            &ZEROS[..n]
        };
        s.write_all(data).await.map_err(|e| e.to_string())?;
        side.bytes += n as u64;
        remaining -= n as u64;
    }
    s.finish().map_err(|e| e.to_string())?;
    // Resolves once the peer has acknowledged everything.
    match s.stopped().await {
        Ok(None) => {}
        Ok(Some(code)) => return Err(format!("stopped by the peer with code {code}")),
        Err(e) => return Err(e.to_string()),
    }
    side.last_s = Some(secs(clock.elapsed()));
    Ok(())
}

async fn sink(
    spec: &RunSpec,
    mut r: RecvStream,
    side: &mut ConnSide,
    clock: Instant,
) -> Result<(), String> {
    while let Some(chunk) = r.read_chunk(usize::MAX).await.map_err(|e| e.to_string())? {
        if spec.verify
            && let Some(at) = spec::mismatch(&chunk, side.bytes)
        {
            return Err(format!("received data differs at offset {at}"));
        }
        let t = secs(clock.elapsed());
        if side.first_s.is_none() {
            side.first_s = Some(t);
        }
        side.last_s = Some(t);
        side.bytes += chunk.len() as u64;
        side.received_at(t);
    }
    Ok(())
}
