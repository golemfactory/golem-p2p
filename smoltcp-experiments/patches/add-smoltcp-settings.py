#!/usr/bin/env python3
"""Adds the knobs of the patched smoltcp (tcp.sack-recovery, tcp.min-rto) to a
scratch copy of smoltcp-experiments. Usage: add-smoltcp-settings.py TREE"""
import sys

tree = sys.argv[1] + '/smoltcp-experiments/src/'


def rep(path, old, new):
    p = tree + path
    s = open(p).read()
    assert s.count(old) == 1, (path, old)
    open(p, 'w').write(s.replace(old, new))


rep('scenario.rs', '''    pub checksums: bool,
    /// The smoltcp version of the nodes' stacks (a node may override it).
    pub stack: TcpStack,
}''', '''    pub checksums: bool,
    /// The smoltcp version of the nodes' stacks (a node may override it).
    pub stack: TcpStack,
    /// Patched smoltcp: SACK-based loss recovery.
    pub sack_recovery: bool,
    /// Patched smoltcp: lower bound of the retransmission timeout.
    pub min_rto: Option<String>,
}''')
rep('scenario.rs', '''            checksums: true,
            stack: TcpStack::V014,
        }''', '''            checksums: true,
            stack: TcpStack::V014,
            sack_recovery: false,
            min_rto: None,
        }''')
# Settings of the patched 0.14 only: refused on a 0.8.1 node.
rep('scenario.rs', '''        ensure!(
            self.stack == TcpStack::V014 || self.cc == crate::spec::Cc::None,''', '''        ensure!(
            self.stack == TcpStack::V014 || (!self.sack_recovery && self.min_rto.is_none()),
            "tcp.sack-recovery and tcp.min-rto need the patched smoltcp 0.14"
        );
        ensure!(
            self.stack == TcpStack::V014 || self.cc == crate::spec::Cc::None,''')
rep('router.rs', '''    s.set_nagle_enabled(t.nagle);''', '''    s.set_nagle_enabled(t.nagle);
    s.set_sack_recovery(t.sack_recovery);
    if let Some(m) = &t.min_rto {
        let d = crate::scenario::parse_duration(m).expect("tcp.min-rto");
        s.set_min_rto(SmolDuration::from_micros(d.as_micros() as u64));
    }''')
