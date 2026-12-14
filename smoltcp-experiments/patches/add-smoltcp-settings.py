#!/usr/bin/env python3
"""Adds the knobs of the patched smoltcp (tcp.sack-recovery, tcp.min-rto) to a
scratch copy of smoltcp-experiments. Usage: knobs.py TREE"""
import sys

tree = sys.argv[1] + '/smoltcp-experiments/src/'


def rep(path, old, new):
    p = tree + path
    s = open(p).read()
    assert s.count(old) == 1, (path, old)
    open(p, 'w').write(s.replace(old, new))


rep('scenario.rs', '''    pub ack_delay: String,
    pub checksums: bool,
}''', '''    pub ack_delay: String,
    pub checksums: bool,
    /// Patched smoltcp: SACK-based loss recovery.
    pub sack_recovery: bool,
    /// Patched smoltcp: lower bound of the retransmission timeout.
    pub min_rto: Option<String>,
}''')
rep('scenario.rs', '''            ack_delay: "10ms".into(),
            checksums: true,
        }''', '''            ack_delay: "10ms".into(),
            checksums: true,
            sack_recovery: false,
            min_rto: None,
        }''')
rep('router.rs', '''    s.set_nagle_enabled(t.nagle);''', '''    s.set_nagle_enabled(t.nagle);
    s.set_sack_recovery(t.sack_recovery);
    if let Some(m) = &t.min_rto {
        let d = crate::scenario::parse_duration(m).expect("tcp.min-rto");
        s.set_min_rto(SmolDuration::from_micros(d.as_micros() as u64));
    }''')
