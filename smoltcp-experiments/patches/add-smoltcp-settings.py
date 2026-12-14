#!/usr/bin/env python3
"""Turns on the settings of the patched smoltcp (tcp.sack-recovery and
tcp.min-rto) in a scratch copy of smoltcp-experiments: sets
router::SMOLTCP_PATCHED and calls Socket::set_sack_recovery and
Socket::set_min_rto on every socket. Usage: add-smoltcp-settings.py TREE"""
import sys

tree = sys.argv[1] + '/smoltcp-experiments/src/'


def rep(path, old, new):
    p = tree + path
    s = open(p).read()
    assert s.count(old) == 1, (path, old)
    open(p, 'w').write(s.replace(old, new))


rep('router.rs', 'pub const SMOLTCP_PATCHED: bool = false;', 'pub const SMOLTCP_PATCHED: bool = true;')
rep('router.rs', '''    s.set_nagle_enabled(t.nagle);''', '''    s.set_nagle_enabled(t.nagle);
    s.set_sack_recovery(t.sack_recovery);
    if let Some(m) = t.min_rto().expect("tcp.min-rto") {
        s.set_min_rto(SmolDuration::from_micros(m.as_micros() as u64));
    }''')
