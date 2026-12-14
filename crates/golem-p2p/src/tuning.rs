//! QUIC settings that decide how fast one connection can go on a long path:
//! flow-control windows and congestion control, and the buffers and path
//! MTU of QUIC datagrams. See [`TransportTuning`].

use std::sync::Arc;

use iroh::endpoint::{MtuDiscoveryConfig, QuicTransportConfigBuilder, VarInt};
use noq_proto::congestion::{Bbr3Config, ControllerFactory, CubicConfig, NewRenoConfig};

/// The QUIC flow-control and congestion settings of an endpoint's
/// connections, see [`Builder::transport_tuning`](crate::Builder::transport_tuning).
///
/// The defaults are the values golem-p2p has always used (those of iroh's
/// QUIC implementation), sized for about 100 Mbit/s at 100 ms round trip.
/// With them one stream carries at most `stream_receive_window` per round
/// trip (1.25 MB: about 33 MiB/s at 36 ms, 8 MiB/s at 150 ms), and all
/// streams of a connection together at most `send_window` per round trip
/// (10 MB). On a faster or longer path, raise the windows to at least the
/// bandwidth-delay product: for 1 Gbit/s at 150 ms that is 19 MB.
///
/// Each endpoint has its own settings, and each window governs one
/// direction:
///
/// * The receive windows (`stream_receive_window`, `receive_window`) are
///   advertised to the peer: they limit what the peer can send to this
///   endpoint.
/// * The send window limits what this endpoint buffers for sending.
///
/// So an upload from a client to a server is capped by the server's receive
/// windows and the client's send window, and a download from the server by
/// the client's receive windows and the server's send window. Large windows
/// on the server alone speed up uploads only if the client's send window is
/// large enough, and downloads not at all.
///
/// The windows are limits, not allocations: an idle connection costs the
/// same with any windows. A connection holds received data only while the
/// application has not read it, and written data only until the peer
/// acknowledges it; but an application that writes faster than the path
/// carries keeps the send buffer as full as the windows allow, so a bulk
/// transfer holds up to `send_window` on the sending side for as long as
/// it runs. A large receive window raises what a peer can make this
/// endpoint hold when the application does not read: up to
/// `stream_receive_window` for each of the 256 concurrent streams of a
/// connection, bounded by `receive_window`. Set `receive_window` when
/// raising the stream window on a node that accepts connections from
/// untrusted peers.
///
/// # Stream windows above 2.5 MB
///
/// The receiving side of iroh's QUIC implementation (noq-proto, version
/// 1.4.0 in this workspace) closes the whole connection with an internal
/// error ("too many gaps in stream buffer") when one stream holds more than
/// 2048 received packets that the application cannot read yet: about 2.8 MB
/// of full-size packets that the application has not read, or that wait
/// behind a lost packet for its retransmission. noq-proto 1.6 removes that
/// case but still closes the connection when more than 1024 packets are
/// missing in between, which a slow-start overshoot into a full router
/// queue causes. With the default stream window (1.25 MB) neither can
/// happen. With a larger one it does even on a loss-free path, when a
/// fast stream's reader falls behind for a moment, so until the
/// implementation is fixed keep the stream window at about 2 MiB and raise
/// the throughput of a long path with several streams and a larger
/// `send_window`. `docs/simulated-network.md` has the details and
/// measurements.
///
/// ```
/// use golem_p2p::TransportTuning;
///
/// // Up to 2 MiB per stream and round trip, 32 MiB per connection.
/// let mut tuning = TransportTuning::default();
/// tuning.stream_receive_window = 2 << 20;
/// tuning.receive_window = Some(32 << 20);
/// tuning.send_window = 32 << 20;
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TransportTuning {
    /// Receiving direction: bytes the peer may send to this endpoint on one
    /// stream beyond what this endpoint's application has read (QUIC stream
    /// flow control). One stream from the peer carries at most this much per
    /// round trip. Default 1 250 000.
    pub stream_receive_window: u64,
    /// Receiving direction: bytes the peer may send to this endpoint on all
    /// streams of a connection together beyond what this endpoint's
    /// application has read (QUIC connection flow control). Default `None`:
    /// no limit beyond the per-stream windows. Values above 2^62 - 1 (the
    /// largest QUIC can express) mean no limit.
    pub receive_window: Option<u64>,
    /// Sending direction: bytes this endpoint keeps unacknowledged on a
    /// connection, all streams together: data its application wrote that
    /// the peer has not acknowledged yet, sent or still buffered. Writes
    /// wait while it is full, so a connection sends at most this much per
    /// round trip, and it bounds the send buffers. A bulk transfer keeps it
    /// as full as the peer's stream window allows; make it larger than the
    /// peer's stream windows of all bulk streams together, or writes on
    /// other streams of the connection wait behind them. Default
    /// 10 000 000.
    pub send_window: u64,
    /// Sending direction: the congestion controller of new connections.
    /// Default [`CongestionController::Cubic`].
    pub congestion_controller: CongestionController,
    /// Sending direction: congestion window of a new path, in bytes. `None`
    /// (the default): the controller's own, 12 000 bytes (ten packets of
    /// 1200 bytes). A larger value shortens the ramp-up on long paths (slow
    /// start doubles the window once per round trip) at the risk of a burst
    /// of losses on a slow path.
    pub initial_window: Option<u64>,
    /// Sending direction, QUIC datagrams: bytes of datagrams this endpoint
    /// holds before QUIC sends them. When it is full, a new datagram makes
    /// QUIC drop the oldest ones. `None` (the default): QUIC's own, 1 MiB.
    pub datagram_send_buffer: Option<usize>,
    /// Receiving direction, QUIC datagrams: bytes of received datagrams the
    /// application has not read yet; when it is full the oldest are
    /// dropped. It is also the largest datagram the peer may send. `None`
    /// (the default): QUIC's own, 1 250 000.
    pub datagram_receive_buffer: Option<usize>,
    /// Path MTU: the UDP payload size a new path starts with, before MTU
    /// discovery. At least 1200 (QUIC clamps lower values). `None` (the
    /// default): QUIC's own, 1200.
    pub initial_mtu: Option<u16>,
    /// Path MTU: the UDP payload size the path is known to carry. QUIC never
    /// goes below it: its black-hole detection lowers the MTU to this value
    /// after repeated losses of large packets only, so setting it to the
    /// path's MTU turns that lowering off (QUIC has no other switch for
    /// it). A value the path does not carry loses every packet above it for
    /// good. At least 1200 (QUIC clamps lower values). `None` (the
    /// default): QUIC's own, 1200.
    pub min_mtu: Option<u16>,
    /// Path MTU: the largest UDP payload size MTU discovery tries. `None`
    /// (the default): QUIC's own, 1452 (an IPv4 path of 1500 bytes; 1432 of
    /// UDP payload on IPv6).
    pub mtu_upper_bound: Option<u16>,
}

/// The congestion controllers of iroh's QUIC implementation (noq).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum CongestionController {
    /// CUBIC (RFC 9438): loss based. The default.
    #[default]
    Cubic,
    /// NewReno (RFC 9002): loss based, halves the window on each congestion
    /// event and then grows it by one packet per round trip.
    NewReno,
    /// BBR version 3 (draft-ietf-ccwg-bbr): model based, paces at the
    /// measured bottleneck rate and does not treat random loss as
    /// congestion.
    Bbr,
}

/// QUIC's default stream receive window (noq's, 1.25 MB).
const DEFAULT_STREAM_RECEIVE_WINDOW: u64 = 1_250_000;
/// QUIC's default send window (noq's, eight stream windows).
const DEFAULT_SEND_WINDOW: u64 = 10_000_000;

impl Default for TransportTuning {
    fn default() -> Self {
        Self {
            stream_receive_window: DEFAULT_STREAM_RECEIVE_WINDOW,
            receive_window: None,
            send_window: DEFAULT_SEND_WINDOW,
            congestion_controller: CongestionController::Cubic,
            initial_window: None,
            datagram_send_buffer: None,
            datagram_receive_buffer: None,
            initial_mtu: None,
            min_mtu: None,
            mtu_upper_bound: None,
        }
    }
}

impl TransportTuning {
    /// Applies the settings to `b`. With the defaults the result is the
    /// configuration `b` already had.
    pub(crate) fn apply(&self, b: QuicTransportConfigBuilder) -> QuicTransportConfigBuilder {
        let varint = |v: u64| VarInt::from_u64(v).unwrap_or(VarInt::MAX);
        let mut b = b
            .stream_receive_window(varint(self.stream_receive_window))
            .receive_window(self.receive_window.map_or(VarInt::MAX, varint))
            .send_window(self.send_window);
        // Leave the controller alone unless asked: QUIC's default is CUBIC
        // with its default initial window.
        if self.congestion_controller != CongestionController::Cubic
            || self.initial_window.is_some()
        {
            b = b.congestion_controller_factory(self.controller_factory());
        }
        // The datagram and MTU settings only when set: `None` keeps QUIC's
        // own values.
        if let Some(v) = self.datagram_send_buffer {
            b = b.datagram_send_buffer_size(v);
        }
        if let Some(v) = self.datagram_receive_buffer {
            b = b.datagram_receive_buffer_size(Some(v));
        }
        if let Some(v) = self.initial_mtu {
            b = b.initial_mtu(v);
        }
        if let Some(v) = self.min_mtu {
            b = b.min_mtu(v);
        }
        if let Some(v) = self.mtu_upper_bound {
            let mut d = MtuDiscoveryConfig::default();
            d.upper_bound(v);
            b = b.mtu_discovery_config(Some(d));
        }
        b
    }

    fn controller_factory(&self) -> Arc<dyn ControllerFactory + Send + Sync + 'static> {
        match self.congestion_controller {
            CongestionController::Cubic => {
                let mut c = CubicConfig::default();
                if let Some(w) = self.initial_window {
                    c.initial_window(w);
                }
                Arc::new(c)
            }
            CongestionController::NewReno => {
                let mut c = NewRenoConfig::default();
                if let Some(w) = self.initial_window {
                    c.initial_window(w);
                }
                Arc::new(c)
            }
            CongestionController::Bbr => {
                let mut c = Bbr3Config::default();
                if let Some(w) = self.initial_window {
                    c.initial_window(w);
                }
                Arc::new(c)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use iroh::endpoint::QuicTransportConfig;

    use super::*;

    /// The configuration of the endpoint's connections before the settings.
    fn base() -> QuicTransportConfigBuilder {
        QuicTransportConfig::builder().max_concurrent_bidi_streams(VarInt::from_u32(256))
    }

    #[test]
    fn defaults_change_nothing() {
        let plain = format!("{:?}", base().build());
        let tuned = format!("{:?}", TransportTuning::default().apply(base()).build());
        assert_eq!(plain, tuned);
        // The values the documentation gives are QUIC's defaults.
        assert!(plain.contains("stream_receive_window: 1250000"), "{plain}");
        assert!(plain.contains("send_window: 10000000"), "{plain}");
        assert!(
            plain.contains(&format!("receive_window: {}", VarInt::MAX)),
            "{plain}"
        );
    }

    #[test]
    fn windows_are_applied() {
        let t = TransportTuning {
            stream_receive_window: 16 << 20,
            receive_window: Some(64 << 20),
            send_window: 32 << 20,
            ..TransportTuning::default()
        };
        let cfg = format!("{:?}", t.apply(base()).build());
        assert!(
            cfg.contains(&format!("stream_receive_window: {}", 16 << 20)),
            "{cfg}"
        );
        assert!(
            cfg.contains(&format!("receive_window: {}", 64 << 20)),
            "{cfg}"
        );
        assert!(cfg.contains(&format!("send_window: {}", 32 << 20)), "{cfg}");
        // Beyond what QUIC can express: no limit.
        let t = TransportTuning {
            receive_window: Some(u64::MAX),
            ..TransportTuning::default()
        };
        let cfg = format!("{:?}", t.apply(base()).build());
        assert!(
            cfg.contains(&format!("receive_window: {}", VarInt::MAX)),
            "{cfg}"
        );
    }

    #[test]
    fn datagram_and_mtu_settings_are_applied() {
        let plain = format!("{:?}", base().build());
        // QUIC's own values, which the documentation gives.
        for v in [
            "initial_mtu: 1200",
            "min_mtu: 1200",
            "upper_bound: 1452",
            "datagram_receive_buffer_size: Some(1250000)",
            "datagram_send_buffer_size: 1048576",
        ] {
            assert!(plain.contains(v), "{v}: {plain}");
        }
        let t = TransportTuning {
            datagram_send_buffer: Some(4 << 20),
            datagram_receive_buffer: Some(8 << 20),
            initial_mtu: Some(1400),
            min_mtu: Some(1300),
            mtu_upper_bound: Some(8952),
            ..TransportTuning::default()
        };
        let cfg = format!("{:?}", t.apply(base()).build());
        for v in [
            "initial_mtu: 1400",
            "min_mtu: 1300",
            "upper_bound: 8952",
            &format!("datagram_receive_buffer_size: Some({})", 8 << 20),
            &format!("datagram_send_buffer_size: {}", 4 << 20),
        ] {
            assert!(cfg.contains(v), "{v}: {cfg}");
        }
        // Only the bound of MTU discovery changes.
        let bound = TransportTuning {
            mtu_upper_bound: Some(1452),
            ..TransportTuning::default()
        };
        assert_eq!(plain, format!("{:?}", bound.apply(base()).build()));
    }
}
