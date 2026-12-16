//! The agent of a kernel node (`smoltcp-experiments kernel-agent`): runs in
//! the node's network namespace as the normal user, started by
//! `kernel-netns.sh up` (or the comparison's driver), and serves `sim`'s
//! runs one at a time. At its start it logs its user and namespaces and
//! opens its device once; if it cannot, it stops there.
//!
//! Per run it opens the device (TUN, or TAP: Ethernet frames, for a VM's
//! interface), listens, passes the device to `sim` (or `listen`, or
//! `ya-relay-measure`'s listener), runs the node's workload on kernel
//! sockets from the start time it is given, and at the stop sends each
//! connection's result with the kernel's TCP_INFO and the namespace's
//! counters. Sockets still open at the stop are reset (`SO_LINGER` 0), so
//! that none outlives the run; connections that finished stay in TIME_WAIT
//! as usual (client ports differ per run).

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    net::{SocketAddr, SocketAddrV4},
    os::fd::{AsFd, OwnedFd},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use golem_p2p_sim::stats::{CpuMeter, Memory};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines},
    net::{
        TcpListener, TcpSocket, TcpStream, UnixListener, UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{oneshot, watch},
};

use super::{
    KernelTcp,
    diag::{self, Diag, Sock},
    proto::{FromAgent, Open, ToAgent, read_line, send_fd, send_no_fd, write_line},
};
use crate::{
    router::{ConnOutcome, Work},
    spec,
};

#[derive(clap::Args, Debug, Clone)]
pub struct AgentArgs {
    /// The TUN or TAP device, in this process's network namespace (which
    /// of the two: its link information, as `ip -d link` shows it).
    #[arg(long)]
    pub device: String,
    /// The Unix socket to serve `sim` (or a listener) on.
    #[arg(long)]
    pub socket: PathBuf,
    /// Write this process's ID here once the socket listens.
    #[arg(long)]
    pub pid_file: Option<PathBuf>,
}

/// Serves runs until killed; first makes sure that it can open its
/// device (if not: an error, before the socket and the pid file exist).
pub async fn run_agent(a: &AgentArgs) -> anyhow::Result<()> {
    check_device(&a.device).context("the kernel agent cannot use its device")?;
    let _ = std::fs::remove_file(&a.socket);
    let listener = UnixListener::bind(&a.socket)
        .with_context(|| format!("listening on {}", a.socket.display()))?;
    if let Some(p) = &a.pid_file {
        std::fs::write(p, format!("{}\n", std::process::id()))?;
    }
    eprintln!(
        "kernel agent: device {} on {}",
        a.device,
        a.socket.display()
    );
    loop {
        let (s, _) = listener.accept().await?;
        if let Err(e) = session(s, a).await {
            eprintln!("kernel agent: run failed: {e:#}");
        }
    }
}

/// What the run's tasks share.
struct Shared {
    open: Open,
    t0: Instant,
    /// Bytes received, by connection.
    received: Vec<AtomicU64>,
    done: Vec<AtomicBool>,
    /// The kernel's view of each connection.
    kernel: Mutex<Vec<Agg>>,
    /// The peer of each connection once it is established (with
    /// `accept_any` a server's is not in the plan).
    peers: Mutex<Vec<Option<SocketAddrV4>>>,
}

/// Samples of one connection.
#[derive(Default)]
struct Agg {
    last: Option<Sock>,
    /// The sender's final word (everything acknowledged), or the
    /// receiver's at the end of its data.
    fin: Option<Sock>,
    samples: u64,
    cwnd_max: u32,
    delivery_max: u64,
    snd_wnd_max: u32,
    rcv_wnd_max: u32,
    unacked_max: u32,
    notsent_max: u32,
    mem_max: [u32; 9],
    series: Vec<[f64; 5]>,
}

impl Shared {
    fn at(&self, t: Instant) -> Option<f64> {
        Some((t.saturating_duration_since(self.t0).as_secs_f64() * 1e6).round() / 1e6)
    }

    fn key(&self, i: usize) -> (SocketAddrV4, SocketAddrV4) {
        let p = &self.open.conns[i];
        let peer = self.peers.lock().expect("poisoned")[i];
        (
            SocketAddrV4::new(self.open.addr, p.local_port),
            peer.unwrap_or(SocketAddrV4::new(p.peer_addr, p.remote_port)),
        )
    }

    fn record(&self, i: usize, s: &Sock, fin: bool) {
        let mut k = self.kernel.lock().expect("poisoned");
        let a = &mut k[i];
        if let Some(info) = &s.info {
            a.samples += 1;
            a.cwnd_max = a.cwnd_max.max(info.snd_cwnd);
            a.delivery_max = a.delivery_max.max(info.delivery_rate);
            a.snd_wnd_max = a.snd_wnd_max.max(info.snd_wnd);
            a.rcv_wnd_max = a.rcv_wnd_max.max(info.rcv_wnd);
            a.unacked_max = a.unacked_max.max(info.unacked);
            a.notsent_max = a.notsent_max.max(info.notsent_bytes);
            if let Some(m) = s.mem {
                for (x, y) in a.mem_max.iter_mut().zip(m) {
                    *x = (*x).max(y);
                }
            }
            if !fin {
                let t = Instant::now().saturating_duration_since(self.t0);
                a.series.push([
                    (t.as_secs_f64() * 1e3).round() / 1e3,
                    f64::from(info.snd_cwnd),
                    f64::from(info.rtt_us) / 1e3,
                    f64::from(info.total_retrans),
                    f64::from(info.unacked),
                ]);
            }
            a.last = Some(s.clone());
            if fin {
                a.fin = Some(s.clone());
            }
        } else if a.last.is_none() {
            a.last = Some(s.clone());
        }
    }

    fn kernel_tcp(&self, i: usize) -> Option<KernelTcp> {
        let k = self.kernel.lock().expect("poisoned");
        let a = &k[i];
        let s = a.fin.as_ref().or(a.last.as_ref())?;
        let mib = |b: u64| b as f64 / f64::from(1u32 << 20);
        let ms = |us: u64| (us as f64 / 1e3 * 10.0).round() / 10.0;
        let mut t = KernelTcp {
            cc: s.cc.clone().unwrap_or_default(),
            state: diag::STATES
                .get(usize::from(s.state))
                .unwrap_or(&"?")
                .to_string(),
            samples: a.samples,
            cwnd_max: a.cwnd_max,
            delivery_rate_max_mib_s: mib(a.delivery_max),
            snd_wnd_max: a.snd_wnd_max,
            rcv_wnd_max: a.rcv_wnd_max,
            unacked_max: a.unacked_max,
            notsent_max: a.notsent_max,
            rmem_alloc_max: a.mem_max[0],
            rcvbuf_max: a.mem_max[1],
            sndbuf_max: a.mem_max[3],
            wmem_queued_max: a.mem_max[5],
            series: a.series.clone(),
            ..KernelTcp::default()
        };
        if let Some(i) = &s.info {
            // TCPI_OPT_TIMESTAMPS, TCPI_OPT_SACK, TCPI_OPT_WSCALE.
            t.timestamps = i.options & 1 != 0;
            t.sack = i.options & 2 != 0;
            t.wscale = (i.options & 4 != 0).then_some((i.wscale & 0x0f, i.wscale >> 4));
            t.retransmits = u64::from(i.total_retrans);
            t.bytes_retrans = i.bytes_retrans;
            t.bytes_sent = i.bytes_sent;
            t.bytes_acked = i.bytes_acked;
            t.bytes_received = i.bytes_received;
            t.data_segs_out = u64::from(i.data_segs_out);
            t.data_segs_in = u64::from(i.data_segs_in);
            t.dsack_dups = u64::from(i.dsack_dups);
            t.reord_seen = u64::from(i.reord_seen);
            t.rcv_ooopack = u64::from(i.rcv_ooopack);
            t.rto_timeouts = u64::from(i.total_rto);
            t.rto_recoveries = u64::from(i.total_rto_recoveries);
            t.rto_time_ms = u64::from(i.total_rto_time_ms);
            t.rtt_ms = ms(u64::from(i.rtt_us));
            t.rttvar_ms = ms(u64::from(i.rttvar_us));
            t.min_rtt_ms = ms(u64::from(i.min_rtt_us));
            t.rto_ms = ms(u64::from(i.rto_us));
            t.cwnd = i.snd_cwnd;
            // 0x7fffffff (TCP_INFINITE_SSTHRESH): never set.
            t.ssthresh = (i.snd_ssthresh < 0x7fff_ffff).then_some(i.snd_ssthresh);
            t.snd_mss = i.snd_mss;
            t.rcv_mss = i.rcv_mss;
            t.reordering = i.reordering;
            t.delivery_rate_mib_s = (mib(i.delivery_rate) * 1e3).round() / 1e3;
            t.pacing_rate_mib_s = (mib(i.pacing_rate) * 1e3).round() / 1e3;
            t.busy_ms = ms(i.busy_us);
            t.rwnd_limited_ms = ms(i.rwnd_limited_us);
            t.sndbuf_limited_ms = ms(i.sndbuf_limited_us);
            t.snd_wnd = i.snd_wnd;
            t.rcv_wnd = i.rcv_wnd;
        }
        Some(t)
    }

    /// One look at connection `i` now (`fin`: as its final state).
    fn look(&self, diag: &mut Diag, i: usize, fin: bool) -> Option<Sock> {
        let (l, r) = self.key(i);
        let s = diag.lookup(l, r).ok().flatten()?;
        self.record(i, &s, fin);
        Some(s)
    }
}

// The device is looked up where this process's network namespace has it:
// netlink (`ip`), `/proc/net`, `/proc/sys/net`, ioctls. Never in sysfs:
// `/sys/class/net` lists the network namespace of whoever mounted sysfs,
// and a process that joined the namespace with `nsenter --net` alone (the
// comparison's helper, harness/relay-test/netns.sh) still has the root
// namespace's sysfs, where the device is not.

/// This process's namespace of `kind` (`net:[4026532...]`).
fn own_ns(kind: &str) -> String {
    std::fs::read_link(format!("/proc/self/ns/{kind}"))
        .map_or_else(|e| format!("? ({e})"), |p| p.display().to_string())
}

/// The device as this network namespace has it (`ip -d -j link show`).
fn link(dev: &str) -> anyhow::Result<Value> {
    let o = std::process::Command::new("ip")
        .args(["-d", "-j", "link", "show", "dev", dev])
        .output()
        .context("running ip (iproute2) to find the device")?;
    if !o.status.success() {
        bail!(
            "no device {dev} in this process's network namespace ({}): {}",
            own_ns("net"),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    let v: Value = serde_json::from_slice(&o.stdout).context("ip's JSON")?;
    v.as_array()
        .and_then(|a| a.first())
        .cloned()
        .with_context(|| format!("ip showed no device {dev}"))
}

/// Whether the device of `link` is a TAP (`Some(true)`) or a TUN
/// (`Some(false)`) device; `None`: neither.
fn tun_kind(link: &Value) -> Option<bool> {
    let info = &link["linkinfo"];
    (info["info_kind"] == "tun").then(|| info["info_data"]["type"] == "tap")
}

/// The facts of `link` for the records: kind, owner, MTU, queue, state.
fn link_facts(link: &Value) -> Value {
    let d = &link["linkinfo"]["info_data"];
    json!({
        "kind": link["linkinfo"]["info_kind"],
        "type": d["type"],
        "user": d["user"],
        "group": d["group"],
        "persist": d["persist"],
        "pi": d["pi"],
        "vnet_hdr": d["vnet_hdr"],
        "multi_queue": d["multi_queue"],
        "mtu": link["mtu"],
        "txqlen": link["txqlen"],
        "address": link["address"],
        "operstate": link["operstate"],
    })
}

/// sysfs's names of `/proc/net/dev`'s columns. There `rx_dropped`
/// includes `rx_missed_errors`, `rx_frame_errors` the length, overrun and
/// CRC errors, `tx_carrier_errors` the aborted, window and heartbeat
/// errors (none of which a TAP device counts).
const NET_DEV: [&str; 16] = [
    "rx_bytes",
    "rx_packets",
    "rx_errors",
    "rx_dropped",
    "rx_fifo_errors",
    "rx_frame_errors",
    "rx_compressed",
    "multicast",
    "tx_bytes",
    "tx_packets",
    "tx_errors",
    "tx_dropped",
    "tx_fifo_errors",
    "collisions",
    "tx_carrier_errors",
    "tx_compressed",
];

/// The device's counters (`/proc/net/dev`, the reading process's network
/// namespace); `None`: the device is not there.
fn dev_stats(dev: &str) -> Option<BTreeMap<String, i64>> {
    parse_net_dev(&std::fs::read_to_string("/proc/net/dev").ok()?, dev)
}

fn parse_net_dev(text: &str, dev: &str) -> Option<BTreeMap<String, i64>> {
    let (_, rest) = text
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(n, _)| n.trim() == dev)?;
    NET_DEV
        .iter()
        .zip(rest.split_whitespace())
        .map(|(k, v)| Some((k.to_string(), v.parse().ok()?)))
        .collect()
}

/// The agent's start: who it runs as, its namespaces, its device as this
/// network namespace has it and as sysfs does, then one opening of the
/// device (closed at once), all on stderr. An agent that cannot open its
/// device stops here, before any run.
fn check_device(dev: &str) -> anyhow::Result<()> {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |k: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(k))
            .map_or("?".to_string(), |v| {
                v.split_whitespace().collect::<Vec<_>>().join(" ")
            })
    };
    eprintln!(
        "kernel agent: pid {}, uid {}, gid {}, effective capabilities {}; namespaces {} {}",
        std::process::id(),
        field("Uid:"),
        field("Gid:"),
        field("CapEff:"),
        own_ns("net"),
        own_ns("mnt"),
    );
    let sysfs = match std::fs::read_dir("/sys/class/net") {
        Ok(d) => {
            let mut n: Vec<String> = d
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            n.sort();
            let more = n.len().saturating_sub(24);
            n.truncate(24);
            if more > 0 {
                n.push(format!("and {more} more"));
            }
            n.join(" ")
        }
        Err(e) => format!("? ({e})"),
    };
    eprintln!(
        "kernel agent: /sys/class/net (the namespace that mounted sysfs; not read for {dev}): {sysfs}"
    );
    let l = link(dev)?;
    eprintln!(
        "kernel agent: {dev} in this network namespace: {}",
        link_facts(&l)
    );
    let tap = tun_kind(&l).with_context(|| format!("{dev} is not a TUN or TAP device"))?;
    drop(open_tun(dev, tap)?);
    eprintln!(
        "kernel agent: {dev} opened as a {} device and closed again",
        if tap { "TAP" } else { "TUN" }
    );
    Ok(())
}

fn read_trim(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().replace('\t', " "))
}

/// `tc -s -j qdisc show dev <dev>` (unprivileged).
async fn qdisc(dev: &str) -> Value {
    let dev = dev.to_string();
    let o = tokio::task::spawn_blocking(move || {
        std::process::Command::new("tc")
            .args(["-s", "-j", "qdisc", "show", "dev", &dev])
            .output()
    })
    .await;
    match o {
        Ok(Ok(o)) if o.status.success() => serde_json::from_slice(&o.stdout).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// The root queue discipline's entry.
fn root_qdisc(v: &Value) -> Option<&Value> {
    v.as_array()?
        .iter()
        .find(|q| q["root"] == json!(true))
        .or_else(|| v.as_array()?.first())
}

/// The kernel settings that matter here, as the namespace has them.
fn sysctls() -> BTreeMap<String, String> {
    const IPV4: &[&str] = &[
        "tcp_rmem",
        "tcp_wmem",
        "tcp_congestion_control",
        "tcp_available_congestion_control",
        "tcp_allowed_congestion_control",
        "tcp_sack",
        "tcp_dsack",
        "tcp_recovery",
        "tcp_early_retrans",
        "tcp_frto",
        "tcp_rto_min_us",
        "tcp_rto_max_ms",
        "tcp_timestamps",
        "tcp_window_scaling",
        "tcp_adv_win_scale",
        "tcp_moderate_rcvbuf",
        "tcp_limit_output_bytes",
        "tcp_notsent_lowat",
        "tcp_autocorking",
        "tcp_slow_start_after_idle",
        "tcp_ecn",
        "tcp_no_metrics_save",
        "tcp_reordering",
        "tcp_max_reordering",
        "tcp_comp_sack_nr",
        "tcp_pacing_ss_ratio",
        "tcp_pacing_ca_ratio",
        "tcp_tso_win_divisor",
        "tcp_min_tso_segs",
        "tcp_mtu_probing",
    ];
    const CORE: &[&str] = &[
        "rmem_max",
        "wmem_max",
        "rmem_default",
        "wmem_default",
        "default_qdisc",
        "netdev_max_backlog",
    ];
    let mut out = BTreeMap::new();
    for k in IPV4 {
        if let Some(v) = read_trim(&format!("/proc/sys/net/ipv4/{k}")) {
            out.insert(format!("net.ipv4.{k}"), v);
        }
    }
    for k in CORE {
        if let Some(v) = read_trim(&format!("/proc/sys/net/core/{k}")) {
            out.insert(format!("net.core.{k}"), v);
        }
    }
    out
}

/// Opens the TUN or TAP device for passing on (as a plain descriptor).
fn open_tun(dev: &str, tap: bool) -> anyhow::Result<OwnedFd> {
    let mut b = tokio_tun::Tun::builder().name(dev);
    if tap {
        b = b.tap();
    }
    let tun = b.build_one().with_context(|| {
        format!("opening the device {dev} (made by the namespace's script, owned by this user)")
    })?;
    let q: tokio_tun::TunQueue = tun.into();
    Ok(q.into())
}

/// The device's features that are on (`ethtool -k`, unprivileged), for
/// the record: a VM's interface here has every offload off.
fn features_on(dev: &str) -> Value {
    match std::process::Command::new("ethtool")
        .args(["-k", dev])
        .output()
    {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| l.contains(": on"))
            .map(|l| l.trim().replace(": on", ""))
            .collect::<Vec<_>>()
            .into(),
        _ => Value::Null,
    }
}

async fn session(s: UnixStream, a: &AgentArgs) -> anyhow::Result<()> {
    let (rd, mut wr) = s.into_split();
    let mut lines = BufReader::new(rd).lines();
    let Some(ToAgent::Open(open)) = read_line(&mut lines).await? else {
        bail!("expected the run's plan");
    };
    let mut open = *open;
    let prepared = match prepare(&open, a).await {
        Ok(p) => open_tun(&a.device, p.tap).map(|fd| (p, fd)),
        Err(e) => Err(e),
    };
    let (p, fd) = match prepared {
        Ok(p) => p,
        Err(e) => {
            eprintln!("kernel agent: run refused: {e:#}");
            send_no_fd(&mut wr).await?;
            write_line(&mut wr, &FromAgent::Failed(format!("{e:#}"))).await?;
            return Ok(());
        }
    };
    open.mss_clamp = p.mss_clamp;
    send_fd(wr.as_ref(), fd.as_fd()).await?;
    drop(fd);
    write_line(&mut wr, &FromAgent::Ready(p.info)).await?;
    let in_us = match read_line(&mut lines).await? {
        Some(ToAgent::Start { in_us }) => in_us,
        _ => return Ok(()),
    };
    let t0 = Instant::now() + Duration::from_micros(in_us);
    run(
        open,
        p.listeners,
        p.before,
        t0,
        &a.device,
        &mut lines,
        &mut wr,
    )
    .await
}

/// The counters before the run.
struct Before {
    counters: BTreeMap<String, i64>,
    /// `None`: the device's counters could not be read.
    dev: Option<BTreeMap<String, i64>>,
    qdisc: Value,
}

/// A run's preparation: its listeners, the Ready facts, the counters
/// before it, the MSS its sockets are clamped to, and whether the device
/// is a TAP device.
struct Prepared {
    listeners: Vec<(u16, TcpListener)>,
    info: Value,
    before: Before,
    mss_clamp: Option<u32>,
    tap: bool,
}

async fn prepare(open: &Open, a: &AgentArgs) -> anyhow::Result<Prepared> {
    let dev = &a.device;
    let l = link(dev)?;
    let tap = tun_kind(&l).with_context(|| format!("{dev} is not a TUN or TAP device"))?;
    let mtu = l["mtu"]
        .as_u64()
        .with_context(|| format!("ip gave no MTU of {dev}"))? as usize;
    // A device MTU above the run's (the datagram carrier's floor, say):
    // the sockets' MSS is clamped to the run's MTU instead.
    if mtu < open.mtu {
        bail!(
            "the device {dev} has MTU {mtu}, the run needs {} (kernel-netns.sh set {} mtu={})",
            open.mtu,
            open.node,
            open.mtu
        );
    }
    let mss_clamp = (mtu > open.mtu).then(|| open.mtu as u32 - 40);
    std::net::TcpListener::bind((open.addr, 0)).with_context(|| {
        format!(
            "namespace {dev} has no address {} (kernel-netns.sh up gives node K 10.99.0.(K+1))",
            open.addr
        )
    })?;
    let mut listeners = Vec::new();
    let mut ports: Vec<u16> = open
        .conns
        .iter()
        .filter(|c| !c.client)
        .map(|c| c.local_port)
        .collect();
    ports.sort_unstable();
    ports.dedup();
    for port in ports {
        let s = TcpSocket::new_v4()?;
        s.set_reuseaddr(true)?;
        if let Some(cc) = &open.cc {
            rustix::net::sockopt::set_tcp_congestion(&s, cc)
                .with_context(|| format!("congestion control {cc}"))?;
        }
        if let Some(m) = mss_clamp {
            socket2::SockRef::from(&s).set_tcp_mss(m)?;
        }
        s.bind(SocketAddr::V4(SocketAddrV4::new(open.addr, port)))
            .with_context(|| format!("listening on port {port}"))?;
        listeners.push((port, s.listen(1024)?));
    }
    let q = qdisc(dev).await;
    let info = json!({
        "device": dev,
        "tap": tap,
        "mac": if tap { l["address"].clone() } else { Value::Null },
        "link": link_facts(&l),
        "netns": own_ns("net"),
        "features_on": features_on(dev),
        // 1, or no file: no IPv6 on the device.
        "ipv6_disabled": read_trim(&format!("/proc/sys/net/ipv6/conf/{dev}/disable_ipv6")),
        "accept_any": open.accept_any,
        "mtu": mtu,
        "mss_clamp": mss_clamp,
        "tx_queue_len": l["txqlen"],
        "qdisc": root_qdisc(&q).map(|r| r["kind"].clone()),
        "qdisc_options": root_qdisc(&q).map(|r| r["options"].clone()),
        "kernel": read_trim("/proc/sys/kernel/osrelease"),
        "sysctl": sysctls(),
    });
    let before = Before {
        counters: diag::counters(),
        dev: dev_stats(dev),
        qdisc: q,
    };
    Ok(Prepared {
        listeners,
        info,
        before,
        mss_clamp,
        tap,
    })
}

/// The run: the workload from `t0` until `Stop`, then the result.
async fn run(
    open: Open,
    listeners: Vec<(u16, TcpListener)>,
    before: Before,
    t0: Instant,
    dev: &str,
    lines: &mut Lines<BufReader<OwnedReadHalf>>,
    wr: &mut OwnedWriteHalf,
) -> anyhow::Result<()> {
    let n = open.conns.len();
    let sh = Arc::new(Shared {
        t0,
        received: (0..n).map(|_| AtomicU64::new(0)).collect(),
        done: (0..n).map(|_| AtomicBool::new(false)).collect(),
        kernel: Mutex::new((0..n).map(|_| Agg::default()).collect()),
        peers: Mutex::new(vec![None; n]),
        open,
    });
    let (stop_tx, stop_rx) = watch::channel(false);

    // Servers: each accepted connection goes to the plan of its client
    // port (`accept_any`: to the next server of its port).
    type Waiting = HashMap<u16, VecDeque<(SocketAddrV4, oneshot::Sender<TcpStream>)>>;
    let waiting: Arc<Mutex<Waiting>> = Arc::default();
    let any = sh.open.accept_any;
    let mut accepted = Vec::new();
    for p in &sh.open.conns {
        if p.client {
            accepted.push(None);
        } else {
            let (tx, rx) = oneshot::channel();
            waiting
                .lock()
                .expect("poisoned")
                .entry(p.local_port)
                .or_default()
                .push_back((SocketAddrV4::new(p.peer_addr, p.remote_port), tx));
            accepted.push(Some(rx));
        }
    }
    let mut aux = Vec::new();
    for (port, l) in listeners {
        let waiting = waiting.clone();
        aux.push(tokio::spawn(async move {
            while let Ok((s, SocketAddr::V4(peer))) = l.accept().await {
                let tx = waiting
                    .lock()
                    .expect("poisoned")
                    .get_mut(&port)
                    .and_then(|q| {
                        let at = q
                            .iter()
                            .position(|(p, _)| *p == peer)
                            .or((any && !q.is_empty()).then_some(0))?;
                        q.remove(at).map(|(_, tx)| tx)
                    });
                if let Some(tx) = tx {
                    let _ = tx.send(s);
                }
            }
        }));
    }

    tokio::time::sleep_until(t0.into()).await;
    let cpu = CpuMeter::start();
    let tasks: Vec<_> = accepted
        .into_iter()
        .enumerate()
        .map(|(i, acc)| tokio::spawn(conn(sh.clone(), i, acc, stop_rx.clone())))
        .collect();
    // TCP_INFO of every connection, sampled.
    {
        let sh = sh.clone();
        let mut stop = stop_rx.clone();
        aux.push(tokio::spawn(async move {
            let Ok(mut d) = Diag::new() else { return };
            let mut tick = tokio::time::interval(sh.open.sample);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = stop.changed() => return,
                }
                let Ok(socks) = d.dump() else { continue };
                for i in 0..sh.open.conns.len() {
                    if sh.done[i].load(Ordering::Acquire) {
                        continue;
                    }
                    let (l, r) = sh.key(i);
                    if let Some(s) = socks
                        .iter()
                        .find(|s| s.local == Some(l) && s.remote == Some(r))
                    {
                        sh.record(i, s, false);
                    }
                }
            }
        }));
    }
    // The queue discipline's backlog, sampled.
    let qmax = Arc::new(Mutex::new((0u64, 0u64)));
    {
        let qmax = qmax.clone();
        let dev = dev.to_string();
        let mut stop = stop_rx.clone();
        aux.push(tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                    _ = stop.changed() => return,
                }
                let q = qdisc(&dev).await;
                if let Some(r) = root_qdisc(&q) {
                    let mut m = qmax.lock().expect("poisoned");
                    m.0 = m.0.max(r["qlen"].as_u64().unwrap_or(0));
                    m.1 = m.1.max(r["backlog"].as_u64().unwrap_or(0));
                }
            }
        }));
    }

    // Progress and `Done` until `Stop` (or `sim` goes away).
    let mut sent = vec![0u64; n];
    let mut done_sent = false;
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            l = read_line::<ToAgent>(lines) => match l {
                Ok(Some(ToAgent::Stop)) | Ok(None) | Err(_) => break,
                Ok(Some(_)) => {}
            },
            _ = tick.tick() => {}
        }
        let mut changed = Vec::new();
        for (i, s) in sent.iter_mut().enumerate() {
            let v = sh.received[i].load(Ordering::Relaxed);
            if v != *s {
                *s = v;
                changed.push((i, v));
            }
        }
        if !changed.is_empty() {
            write_line(wr, &FromAgent::Progress(changed)).await?;
        }
        if !done_sent && sh.done.iter().all(|d| d.load(Ordering::Acquire)) {
            done_sent = true;
            write_line(wr, &FromAgent::Done).await?;
        }
    }
    let wall = t0.elapsed().as_secs_f64();
    let cpu = cpu.read();
    let _ = stop_tx.send(true);
    let mut conns = Vec::new();
    for t in tasks {
        conns.push(t.await.unwrap_or_default());
    }
    for t in aux {
        t.abort();
    }
    for (i, c) in conns.iter_mut().enumerate() {
        c.kernel = sh.kernel_tcp(i);
    }
    let counters = diag::delta(&before.counters, &diag::counters());
    // `null`: not read (no drops can be told).
    let devd = match (&before.dev, dev_stats(dev)) {
        (Some(b), Some(a)) => json!(diag::delta(b, &a)),
        _ => Value::Null,
    };
    let q = qdisc(dev).await;
    let (qlen_max, backlog_max) = *qmax.lock().expect("poisoned");
    let qd = |v: &Value, k: &str| root_qdisc(v).and_then(|r| r[k].as_i64()).unwrap_or(0);
    let mem = Memory::now();
    let report = json!({
        "wall_s": (wall * 1e3).round() / 1e3,
        "cpu_cores": (cpu.cores * 1e3).round() / 1e3,
        "cpu_s": (cpu.cores * wall * 1e3).round() / 1e3,
        "max_thread_cores": (cpu.max_thread_cores * 1e3).round() / 1e3,
        "rss": mem.rss,
        "counters": counters,
        "device": devd,
        "qdisc": {
            "kind": root_qdisc(&q).map(|r| r["kind"].clone()),
            "drops": qd(&q, "drops") - qd(&before.qdisc, "drops"),
            "overlimits": qd(&q, "overlimits") - qd(&before.qdisc, "overlimits"),
            "requeues": qd(&q, "requeues") - qd(&before.qdisc, "requeues"),
            "packets": qd(&q, "packets") - qd(&before.qdisc, "packets"),
            "qlen_max_sampled": qlen_max,
            "backlog_max_sampled": backlog_max,
            "after": root_qdisc(&q),
        },
    });
    write_line(wr, &FromAgent::Result { conns, report }).await?;
    Ok(())
}

/// One connection, until it finished its part and the stop came; the
/// socket is reset at the stop if still open.
async fn conn(
    sh: Arc<Shared>,
    i: usize,
    accepted: Option<oneshot::Receiver<TcpStream>>,
    mut stop: watch::Receiver<bool>,
) -> ConnOutcome {
    let p = sh.open.conns[i].clone();
    let mut out = ConnOutcome {
        slot: p.slot,
        transfer: p.transfer,
        index: p.index,
        client: p.client,
        sends: matches!(p.work, Work::Send { .. }),
        ..ConnOutcome::default()
    };
    let mut stream: Option<TcpStream> = None;
    {
        let work = work(&sh, i, &mut out, &mut stream, accepted);
        tokio::select! {
            r = work => {
                if let Err(e) = r {
                    out.error.get_or_insert(e);
                    out.done = true;
                }
            }
            _ = stop.wait_for(|s| *s) => {}
        }
    }
    sh.done[i].store(true, Ordering::Release);
    let _ = stop.wait_for(|s| *s).await;
    if !out.done && out.error.is_none() {
        out.error = Some("not complete".into());
    }
    if let Some(s) = stream {
        // No orphan may linger into the next run.
        let _ = rustix::net::sockopt::set_socket_linger(&s, Some(Duration::ZERO));
        drop(s);
    }
    out
}

const CHUNK: usize = 256 << 10;
/// How far a slow reader (`read-rate`) may catch up after waiting for data.
const READ_SLACK: Duration = Duration::from_millis(10);

fn io_error(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::ConnectionReset => "connection reset".into(),
        std::io::ErrorKind::ConnectionRefused => "connection refused".into(),
        _ => e.to_string(),
    }
}

/// The connection's work; `Err`: what went wrong (it is done then).
async fn work(
    sh: &Shared,
    i: usize,
    out: &mut ConnOutcome,
    stream: &mut Option<TcpStream>,
    accepted: Option<oneshot::Receiver<TcpStream>>,
) -> Result<(), String> {
    let p = &sh.open.conns[i];
    let s = match accepted {
        None => {
            tokio::time::sleep_until((sh.t0 + p.start).into()).await;
            out.connect_s = sh.at(Instant::now());
            let sock = TcpSocket::new_v4().map_err(|e| e.to_string())?;
            sock.set_reuseaddr(true).map_err(|e| e.to_string())?;
            if let Some(cc) = &sh.open.cc {
                rustix::net::sockopt::set_tcp_congestion(&sock, cc)
                    .map_err(|e| format!("congestion control {cc}: {e}"))?;
            }
            if let Some(m) = sh.open.mss_clamp {
                socket2::SockRef::from(&sock)
                    .set_tcp_mss(m)
                    .map_err(|e| format!("TCP_MAXSEG: {e}"))?;
            }
            sock.bind(SocketAddr::V4(SocketAddrV4::new(
                sh.open.addr,
                p.local_port,
            )))
            .map_err(|e| format!("bind: {e}"))?;
            sock.connect(SocketAddr::V4(SocketAddrV4::new(
                p.peer_addr,
                p.remote_port,
            )))
            .await
            .map_err(|e| format!("connect: {}", io_error(&e)))?
        }
        Some(rx) => rx.await.map_err(|_| "never accepted".to_string())?,
    };
    out.established_s = sh.at(Instant::now());
    if let Ok(SocketAddr::V4(peer)) = s.peer_addr() {
        sh.peers.lock().expect("poisoned")[i] = Some(peer);
        if sh.open.accept_any {
            out.peer_port = Some(peer.port());
        }
    }
    let _ = s.set_nodelay(sh.open.nodelay);
    let s = stream.insert(s);
    let end = sh.t0 + p.end;
    let mut diag = Diag::new().map_err(|e| e.to_string())?;
    match p.work {
        Work::Send { amount } => {
            out.first_s = out.established_s;
            let mut remaining = amount;
            let mut buf = vec![0u8; CHUNK];
            // The pattern of `buf` starts at stream offset `filled`.
            let mut filled = 0u64;
            let mut offset = 0u64;
            if sh.open.verify {
                spec::fill(&mut buf, 0);
            }
            while remaining > 0 && Instant::now() < end {
                match tokio::time::timeout_at(end.into(), s.writable()).await {
                    Err(_) => break,
                    Ok(r) => r.map_err(|e| io_error(&e))?,
                }
                if offset - filled >= CHUNK as u64 {
                    filled = offset;
                    if sh.open.verify {
                        spec::fill(&mut buf, filled);
                    }
                }
                let from = (offset - filled) as usize;
                let n = (CHUNK - from).min(usize::try_from(remaining).unwrap_or(usize::MAX));
                match s.try_write(&buf[from..from + n]) {
                    Ok(k) => {
                        offset += k as u64;
                        out.bytes += k as u64;
                        remaining -= k as u64;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(io_error(&e)),
                }
            }
            // Wait until everything written is acknowledged: the kernel's
            // last word on the connection. Then the FIN; done when it is
            // acknowledged (as smoltcp's sender: FIN-WAIT-2 or TIME-WAIT).
            loop {
                match sh.look(&mut diag, i, true) {
                    Some(k) if k.wqueue > 0 => {}
                    _ => break,
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            s.shutdown().await.map_err(|e| io_error(&e))?;
            wait_fin_acked(sh, &mut diag, i).await?;
            out.last_s = sh.at(Instant::now());
            out.done = true;
        }
        Work::Receive => {
            // A slow reader reads at most `read_rate` bytes a second until
            // the end, in reads of at most 1/100 s of it: after each read
            // it waits as long as the bytes take at that rate. A reader
            // that waited for data catches up by at most READ_SLACK, so it
            // never reads faster than the rate for longer than that. A
            // stalled one (0) reads nothing until the end.
            let rate = p.read_rate;
            if rate == Some(0) {
                tokio::time::sleep_until(end.into()).await;
            }
            let chunk = rate
                .filter(|r| *r > 0)
                .map_or(CHUNK, |r| (r / 100).clamp(1024, CHUNK as u64) as usize);
            let mut buf = vec![0u8; CHUNK];
            let mut last: Option<Instant> = None;
            let mut next_read: Option<Instant> = None;
            loop {
                if let Some(t) = next_read.filter(|t| *t < end) {
                    tokio::time::sleep_until(t.into()).await;
                }
                let limited = Instant::now() < end && rate.is_some_and(|r| r > 0);
                let most = if limited { chunk } else { CHUNK };
                let n = s.read(&mut buf[..most]).await.map_err(|e| io_error(&e))?;
                let now = Instant::now();
                if n == 0 {
                    break;
                }
                if let Some(r) = rate.filter(|r| *r > 0 && limited) {
                    let floor = now.checked_sub(READ_SLACK).unwrap_or(now);
                    let from = next_read.map_or(now, |t| t.max(floor));
                    next_read = Some(from + Duration::from_secs_f64(n as f64 / r as f64));
                }
                if sh.open.verify
                    && let Some(at) = spec::mismatch(&buf[..n], out.bytes)
                {
                    out.error
                        .get_or_insert_with(|| format!("received data differs at offset {at}"));
                }
                out.bytes += n as u64;
                sh.received[i].store(out.bytes, Ordering::Relaxed);
                if let Some(l) = last {
                    let gap = now.saturating_duration_since(l);
                    if gap > sh.open.stall {
                        out.stalls += 1;
                        if out.stall_gaps.len() < 20 {
                            let ms = (gap.as_secs_f64() * 1e4).round() / 10.0;
                            out.stall_gaps.push((sh.at(now).unwrap_or(0.0), ms));
                        }
                    }
                    out.stall_max_ms = out.stall_max_ms.max(gap.as_secs_f64() * 1e3);
                }
                last = Some(now);
                if out.first_s.is_none() {
                    out.first_s = sh.at(now);
                }
                out.last_s = sh.at(now);
            }
            sh.look(&mut diag, i, true);
            s.shutdown().await.map_err(|e| io_error(&e))?;
            out.done = true;
        }
        Work::Requester {
            every,
            request,
            response,
        } => {
            let req = vec![0x5a; request];
            let mut buf = vec![0u8; CHUNK];
            let mut next = Instant::now();
            while next < end {
                tokio::time::sleep_until(next.into()).await;
                let sent = Instant::now();
                if sent.saturating_duration_since(next) > Duration::from_millis(1) {
                    out.late_requests += 1;
                }
                s.write_all(&req).await.map_err(|e| io_error(&e))?;
                let mut got = 0;
                while got < response {
                    let n = s.read(&mut buf).await.map_err(|e| io_error(&e))?;
                    if n == 0 {
                        return Err("the responder closed".into());
                    }
                    got += n;
                    out.bytes += n as u64;
                }
                out.latencies_ms.push(sent.elapsed().as_secs_f64() * 1e3);
                next += every;
                let now = Instant::now();
                while next <= now {
                    next += every;
                }
            }
            sh.look(&mut diag, i, true);
            s.shutdown().await.map_err(|e| io_error(&e))?;
            wait_fin_acked(sh, &mut diag, i).await?;
            out.done = true;
        }
        Work::Responder { request, response } => {
            let mut buf = vec![0u8; CHUNK];
            let answer = vec![0xa5; CHUNK];
            let mut pending = 0usize;
            loop {
                let n = s.read(&mut buf).await.map_err(|e| io_error(&e))?;
                if n == 0 {
                    break;
                }
                out.bytes += n as u64;
                pending += n;
                let mut to_send = 0;
                while pending >= request {
                    pending -= request;
                    to_send += response;
                }
                while to_send > 0 {
                    let k = to_send.min(CHUNK);
                    s.write_all(&answer[..k]).await.map_err(|e| io_error(&e))?;
                    to_send -= k;
                }
            }
            sh.look(&mut diag, i, true);
            s.shutdown().await.map_err(|e| io_error(&e))?;
            out.done = true;
        }
        Work::Idle => {
            tokio::time::sleep_until(end.into()).await;
            s.shutdown().await.map_err(|e| io_error(&e))?;
            let mut buf = [0u8; 1024];
            while s.read(&mut buf).await.map_err(|e| io_error(&e))? > 0 {}
            wait_fin_acked(sh, &mut diag, i).await?;
            out.done = true;
        }
    }
    Ok(())
}

/// Until this end's FIN is acknowledged (FIN-WAIT-2, TIME-WAIT or gone).
async fn wait_fin_acked(sh: &Shared, diag: &mut Diag, i: usize) -> Result<(), String> {
    loop {
        let (l, r) = sh.key(i);
        match diag.lookup(l, r) {
            Ok(Some(k)) if k.state != diag::FIN_WAIT2 && k.state != diag::TIME_WAIT => {}
            Ok(_) => return Ok(()),
            Err(e) => return Err(e.to_string()),
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_counters_from_proc_net_dev() {
        let text = "Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:    1200      12    0    0    0     0          0         0     1200      12    0    0    0     0       0          0
   vm0:12345678  9000    0    2    0     0          0         0 87654321    8000    0   17    0     0       0          0
";
        let s = parse_net_dev(text, "vm0").expect("vm0 is there");
        assert_eq!(s["rx_bytes"], 12_345_678);
        assert_eq!(s["rx_dropped"], 2);
        assert_eq!(s["tx_packets"], 8000);
        assert_eq!(s["tx_dropped"], 17);
        assert_eq!(s.len(), NET_DEV.len());
        assert!(parse_net_dev(text, "vm1").is_none());
        assert!(parse_net_dev(text, "m0").is_none());
    }

    #[test]
    fn device_kind_from_ip_link() {
        // `ip -d -j link show dev vm0` (iproute2 6.1) of a TAP device made
        // by `ip tuntap add dev vm0 mode tap user runner group runner`.
        let tap: Value = serde_json::from_str(
            r#"{"ifindex":2,"ifname":"vm0","flags":["NO-CARRIER","BROADCAST","MULTICAST","UP"],
            "mtu":1220,"qdisc":"fq_codel","operstate":"DOWN","txqlen":10000,"link_type":"ether",
            "address":"16:9b:6e:1f:4c:39","linkinfo":{"info_kind":"tun","info_data":{"type":"tap",
            "pi":false,"vnet_hdr":false,"multi_queue":false,"persist":true,"user":"runner",
            "group":"runner"}}}"#,
        )
        .expect("JSON");
        assert_eq!(tun_kind(&tap), Some(true));
        let f = link_facts(&tap);
        assert_eq!(f["user"], "runner");
        assert_eq!(f["mtu"], 1220);
        assert_eq!(f["address"], "16:9b:6e:1f:4c:39");
        let mut tun = tap.clone();
        tun["linkinfo"]["info_data"]["type"] = json!("tun");
        assert_eq!(tun_kind(&tun), Some(false));
        let veth: Value =
            serde_json::from_str(r#"{"ifname":"eth0","mtu":1500,"linkinfo":{"info_kind":"veth"}}"#)
                .expect("JSON");
        assert_eq!(tun_kind(&veth), None);
        let lo: Value = serde_json::from_str(r#"{"ifname":"lo","mtu":65536}"#).expect("JSON");
        assert_eq!(tun_kind(&lo), None);
    }

    #[test]
    fn a_missing_device_is_named_with_the_namespace() {
        let e = link("rc-no-such-device0").expect_err("no such device");
        let e = format!("{e:#}");
        assert!(e.contains("no device rc-no-such-device0"), "{e}");
        assert!(e.contains("net:["), "{e}");
    }
}
