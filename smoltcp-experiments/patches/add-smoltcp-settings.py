#!/usr/bin/env python3
"""Turns on the settings of the patched smoltcp in a scratch copy of
smoltcp-experiments.

    add-smoltcp-settings.py TREE [--recv-limit] [--no-sack]

By default for smoltcp with the SACK-recovery patch (tcp.sack-recovery and
tcp.min-rto): sets router::SMOLTCP_PATCHED and calls
Socket::set_sack_recovery and Socket::set_min_rto on every socket.
--recv-limit, for smoltcp with the receive-limit patch (tcp.buffers =
"shared"): sets router::SMOLTCP_RECV_LIMIT and makes router::set_recv_limit
call Socket::set_recv_limit. --no-sack leaves the SACK settings out (smoltcp
with the receive-limit patch only)."""
import sys

args = sys.argv[1:]
tree = [a for a in args if not a.startswith('--')][0] + '/smoltcp-experiments/src/'
unknown = [a for a in args if a.startswith('--') and a not in ('--recv-limit', '--no-sack')]
if unknown:
    sys.exit(f'unknown options {unknown}')


def rep(path, old, new):
    p = tree + path
    s = open(p).read()
    assert s.count(old) == 1, (path, old)
    open(p, 'w').write(s.replace(old, new))


if '--no-sack' not in args:
    rep('router.rs', 'pub const SMOLTCP_PATCHED: bool = false;', 'pub const SMOLTCP_PATCHED: bool = true;')
    rep('router.rs', '''    s.set_nagle_enabled(t.nagle);''', '''    s.set_nagle_enabled(t.nagle);
    s.set_sack_recovery(t.sack_recovery);
    if let Some(m) = t.min_rto().expect("tcp.min-rto") {
        s.set_min_rto(SmolDuration::from_micros(m.as_micros() as u64));
    }''')
if '--recv-limit' in args:
    rep('router.rs', 'pub const SMOLTCP_RECV_LIMIT: bool = false;', 'pub const SMOLTCP_RECV_LIMIT: bool = true;')
    rep('router.rs', '''fn set_recv_limit(s: &mut tcp::Socket<'static>, limit: Option<usize>) {}''',
        '''fn set_recv_limit(s: &mut tcp::Socket<'static>, limit: Option<usize>) {
    s.set_recv_limit(limit);
}''')
