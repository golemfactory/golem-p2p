#!/usr/bin/env python3
"""The measurement matrix of docs/tcp-over-quic-results.md and
docs/smoltcp-versions.md.

    matrix.py cells TABLE
        prints the cells of a table (A, B, Bs, C, D, E, F, G; VA to VG, VBW,
        VM, VS, VT, VAF and VFX of docs/smoltcp-versions.md), one per line:
        `ID|BUILD|ARGUMENTS`
    matrix.py run TABLE RESULTS [--repeat 3] [--cpus 0,2,4] --bin BUILD=PATH ...
        runs the cells one at a time, from the repository root, appending
        the JSON lines to RESULTS (label = cell id); cells that already have
        REPEAT runs there are skipped, so an interrupted table resumes
    matrix.py summary RESULTS [--prefix ID] [COLUMN ...]
        per cell the median of its runs and the range, as a Markdown table

Builds: `shipped` and `patched` are smoltcp-experiments built from this
repository and with large-window QUIC (docs/simulated-network.md, section
5); `asm32` and `smol` are the patched build with smoltcp variants (32
assembler segments; also SACK recovery and a settable minimum RTO, the
`tcp.sack-recovery` and `tcp.min-rto` keys); `raw-shipped` and `raw-patched`
are golem-p2p-sim of the same builds, plain QUIC streams for comparison;
`timerfix` and `patched-timerfix` are the first two with ya-smoltcp
replaced by its timer-fix branch (table VT), `asmfix` and `patched-asmfix`
with ya-smoltcp's assembler fix (table VAF), `fixes` and `patched-fixes`
with the timer, assembler and retransmit fixes (table VFX; patches/). Cells
of a build without `--bin` are skipped."""

import argparse
import json
import os
import shlex
import statistics
import subprocess
import sys
from collections import OrderedDict

SC = 'smoltcp-experiments/scenarios'
PAIR = f'sim --scenario {SC}/pair.toml --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s'
L1G = '--set network.rate=1gbit --set network.queue=4MiB'
UNL = '--set network.rate=unlimited'
LARGE32 = '--set quic.stream-window=32MiB --set quic.send-window=128MiB'
LARGE16 = '--set quic.stream-window=16MiB --set quic.send-window=64MiB'
DELAY = {'36': '18ms', '90': '45ms', '150': '75ms'}
GE = "--set 'network.loss={ model = \"gilbert-elliott\", p = \"0.01%\", r = \"10%\" }'"


def j(*parts):
    return ' '.join(p for p in parts if p)


def table_a():
    """One connection, no loss: round trip, link, QUIC windows, carrier,
    TCP buffer against the window; raw QUIC streams for comparison."""
    out = []
    links = {'1g': L1G, 'unl': UNL}
    wins = {'def': ('shipped', 1250000, ''), 'large': ('patched', 32 << 20, LARGE32)}
    for r, d in DELAY.items():
        for link, la in links.items():
            for w, (build, buf, qa) in wins.items():
                for car in ['stream', 'datagram']:
                    sizes = [('m', buf)]
                    if r == '90' and link == '1g':
                        sizes += [('s', buf // 2), ('l', buf * 2)]
                    for tag, size in sizes:
                        out.append((f'A-{car}-{w}-{link}-r{r}-b{tag}', build,
                                    j(PAIR, f'--set network.delay={d}', la, qa, f'--set carrier.kind={car}',
                                      f'--set tcp.buffer={size}')))
    for r, d in DELAY.items():
        ms = d[:-2]
        for link, la in {'1g': '--rate 1gbit --queue 4MiB', 'unl': '--rate unlimited'}.items():
            base = f'--delay-ms {ms} {la} --secs 12 --threads 2 --sim-spin-us 0'
            out.append((f'A-raw-def-{link}-r{r}', 'raw-shipped', base))
            out.append((f'A-raw-large-{link}-r{r}', 'raw-patched',
                        f'{base} --stream-window 32MiB --send-window 128MiB'))
    return out


def table_b():
    """Random loss: QUIC's controller, carrier, smoltcp's controller."""
    out = []
    for r in ['36', '90']:
        for loss in ['0.01', '0.1', '1']:
            for q in ['cubic', 'bbr']:
                for car, tccs in [('stream', ['none', 'reno']), ('stream-drop', ['none', 'reno']),
                                  ('datagram', ['none', 'reno', 'cubic'])]:
                    for t in tccs:
                        out.append((f'B-{car}-q{q}-t{t}-r{r}-l{loss}', 'patched',
                                    j(PAIR, f'--set network.delay={DELAY[r]}', L1G, f'--set network.loss={loss}%',
                                      LARGE16, '--set tcp.buffer=16MiB', f'--set quic.cc={q}',
                                      f'--set carrier.kind={car}', f'--set tcp.cc={t}')))
    for car, t in [('stream', 'none'), ('datagram', 'none'), ('datagram', 'reno')]:
        out.append((f'B-ge-{car}-qbbr-t{t}-r90', 'patched',
                    j(PAIR, '--set network.delay=45ms', L1G, GE, LARGE16, '--set tcp.buffer=16MiB',
                      '--set quic.cc=bbr', f'--set carrier.kind={car}', f'--set tcp.cc={t}')))
    return out


def table_bs():
    """The datagram carrier under loss with smoltcp variants."""
    out = []
    variants = [('asm32', 'asm32', ''), ('sack', 'smol', '--set tcp.sack-recovery=true'),
                ('sackrto', 'smol', '--set tcp.sack-recovery=true --set tcp.min-rto=200ms')]
    cases = [(f'r{r}-l{loss}', f'--set network.delay={DELAY[r]} --set network.loss={loss}%')
             for r in ['36', '90'] for loss in ['0.1', '1']]
    cases.append(('ge-r90', f'--set network.delay=45ms {GE}'))
    for cid, net in cases:
        for t in ['none', 'reno']:
            for vid, build, extra in variants:
                out.append((f'Bs-{vid}-t{t}-{cid}', build,
                            j(PAIR, net, L1G, LARGE16, '--set tcp.buffer=16MiB', '--set quic.cc=bbr',
                              '--set carrier.kind=datagram', f'--set tcp.cc={t}', extra)))
    return out


def table_c():
    """stream against stream-drop with queues of 64, 1024 and 8192 packets."""
    out = []
    for loss, qs in [('0', ['cubic']), ('0.1', ['cubic', 'bbr'])]:
        for q in qs:
            for car, queue in [('stream', None), ('stream-drop', 64), ('stream-drop', 1024), ('stream-drop', 8192)]:
                for t in ['none', 'reno']:
                    name = car if queue is None else f'drop{queue}'
                    out.append((f'C-{name}-q{q}-t{t}-l{loss}', 'patched',
                                j(PAIR, '--set network.delay=45ms', L1G,
                                  f'--set network.loss={loss}%' if loss != '0' else '', LARGE16,
                                  '--set tcp.buffer=16MiB', f'--set quic.cc={q}', f'--set carrier.kind={car}',
                                  f'--set carrier.queue={queue}p' if queue else '', f'--set tcp.cc={t}')))
    return out


def table_d():
    """1, 4 and 16 parallel connections on one pair, 16 MiB of TCP buffer
    between them."""
    out = []
    for loss, q in [('0', 'cubic'), ('0.1', 'bbr')]:
        for n in [1, 4, 16]:
            buf = f'{16 // n}MiB'
            for name, car, extra, t in [('stream', 'stream', '', 'none'),
                                        ('perconn', 'stream', '--set carrier.lanes=per-connection', 'none'),
                                        ('datagram', 'datagram', '', 'reno')]:
                out.append((f'D-{name}-n{n}-l{loss}', 'patched',
                            j(PAIR, '--set network.delay=45ms', L1G,
                              f'--set network.loss={loss}%' if loss != '0' else '', LARGE16,
                              f'--set tcp.buffer={buf}', f'--set quic.cc={q}', f'--set carrier.kind={car}', extra,
                              f'--set tcp.cc={t}', f'--set transfer.0.connections={n}', '--set run.stall=100ms')))
    return out


def table_e():
    """Several nodes on a star of 1 Gbit/s access links, 90 ms apart."""
    out = []
    base = j('--set run.grace=5s', *[f'--set transfer.{i}.duration=12s' for i in range(4)])
    down = j(*[f'--set transfer.{i}.direction=download' for i in range(4)])
    cases = [('fanout-up', 'fan-out', ''), ('fanout-down', 'fan-out', down), ('fanin-up', 'fan-in', ''),
             ('fanin-down', 'fan-in', down), ('exchange', 'exchange', '')]
    for cid, f, extra in cases:
        out.append((f'E-{cid}-def', 'shipped', j(f'sim --scenario {SC}/{f}.toml', base, extra)))
        out.append((f'E-{cid}-large', 'patched',
                    j(f'sim --scenario {SC}/{f}.toml', base, extra, LARGE16, '--set tcp.buffer=16MiB')))
    for cid, f in [('fanout-up', 'fan-out'), ('fanin-up', 'fan-in')]:
        out.append((f'E-{cid}-dgram-large', 'patched',
                    j(f'sim --scenario {SC}/{f}.toml', base, '--set tcp.buffer=16MiB', '--set carrier.kind=datagram')))
    return out


def table_f():
    """Small requests beside a bulk upload on the same pair."""
    out = []
    base = f'sim --scenario {SC}/interactive.toml --set run.threads=2 --set run.grace=5s'
    wins = {'def': ('shipped', '--set quic.send-window=2500kB --set tcp.buffer=1250kB'),
            'large': ('patched', '--set quic.stream-window=16MiB --set quic.send-window=32MiB --set tcp.buffer=16MiB')}
    for w, (build, wa) in wins.items():
        for name, extra in [('stream', ''), ('perconn', '--set carrier.lanes=per-connection'),
                            ('datagram', '--set carrier.kind=datagram')]:
            out.append((f'F-{name}-{w}', build, j(base, wa, extra)))
    for name, extra in [('stream', ''), ('datagram', '--set carrier.kind=datagram')]:
        out.append((f'F-alone-{name}-def', 'shipped', j(base, wins['def'][1], '--set transfer.0.amount=1', extra)))
    return out


def table_g():
    """The IP MTU of the stream carrier."""
    out = []
    for link, la in [('1g', L1G), ('unl', UNL)]:
        for mtu in [1220, 1500, 9000, 65535]:
            out.append((f'G-mtu{mtu}-{link}', 'patched',
                        j(PAIR, '--set network.delay=45ms', la, LARGE32, '--set tcp.buffer=32MiB',
                          f'--set tcp.mtu={mtu}')))
    return out


# docs/smoltcp-versions.md: the cells above on smoltcp 0.8.1 (`ya-smoltcp`,
# the fork yagna's VPN links). The id of a 0.8.1 cell is `V081-` and the id
# of the 0.14 cell; each table also runs one 0.14 cell again, as `V014-` and
# its id. 0.8.1 has no congestion control: only cells with `tcp.cc` none.
V081 = '--set tcp.stack=0.8.1'


def _cc_none(cid):
    return '-treno' not in cid and '-tcubic' not in cid


def _v081(cells, keep=lambda cid: True):
    return [(f'V081-{cid}', build, j(cell, V081)) for cid, build, cell in cells if keep(cid) and _cc_none(cid)]


def _again(table, cid):
    """A 0.14 cell of an earlier table, run again in the same session."""
    for c, build, cell in table():
        if c == cid:
            return [(f'V014-{c}', build, cell)]
    raise KeyError(cid)


def _cell(table, cid):
    return [c for c in table() if c[0] == cid]


def table_va():
    """Table A on 0.8.1 (TCP cells only); two more 0.14 cells again where
    0.8.1 differed (the rate at 150 ms, the CPU of the datagram carrier)."""
    again = [_again(table_a, c)[0] for c in ['A-stream-def-1g-r90-bm', 'A-stream-large-1g-r150-bm',
                                             'A-datagram-def-unl-r90-bm']]
    return again + _v081(table_a(), lambda c: not c.startswith('A-raw'))


def table_vb():
    """Table B on 0.8.1, smoltcp's controller `none` only."""
    return _again(table_b, 'B-stream-qbbr-tnone-r90-l0.1') + _v081(table_b())


def table_vc():
    """Table C on 0.8.1."""
    return _again(table_c, 'C-drop1024-qcubic-tnone-l0.1') + _v081(table_c())


def table_vd():
    """Table D on 0.8.1: one stream and a stream per connection."""
    return _again(table_d, 'D-stream-n4-l0') + _v081(table_d(), lambda c: not c.startswith('D-datagram'))


def table_ve():
    """Table E on 0.8.1; the exchange last."""
    cells = sorted(table_e(), key=lambda c: c[0].startswith('E-exchange'))
    return _again(table_e, 'E-fanin-up-def') + _v081(cells)


def table_vf():
    """Table F on 0.8.1: one stream and a stream per connection."""
    keep = ('F-stream-def', 'F-perconn-def', 'F-stream-large', 'F-perconn-large', 'F-alone-stream-def')
    return _again(table_f, 'F-stream-def') + _v081(table_f(), lambda c: c in keep)


def table_vg():
    """Table G on 0.8.1."""
    return _again(table_g, 'G-mtu1500-1g') + _v081(table_g())


def table_vm():
    """A 0.14 node and a 0.8.1 node: `Vmix-s081-` the sender (node a) on
    0.8.1, `Vmix-r081-` the receiver (node b)."""
    cells = [c for c in table_a() if c[0].startswith('A-') and '-r90-bm' in c[0] and not c[0].startswith('A-raw')]
    cells += _cell(table_b, 'B-stream-qbbr-tnone-r90-l0.1') + _cell(table_b, 'B-datagram-qbbr-tnone-r90-l1')
    out = []
    for cid, build, cell in cells:
        out.append((f'Vmix-s081-{cid}', build, j(cell, '--set node.0.tcp-stack=0.8.1')))
        out.append((f'Vmix-r081-{cid}', build, j(cell, '--set node.1.tcp-stack=0.8.1')))
    return out


# yagna's VPN as it ships (requestor side, ya-relay-stack): IP MTU 1386
# (1400 on Ethernet), receive buffer 4 MiB, send buffer 512 KiB (the
# per-peer send budget), Nagle off, delayed ACK 40 ms, the stack polled on
# events and every 250 ms, frames to QUIC through a queue of 1024 that
# drops when full; QUIC as golem-p2p ships it.
VPN = j('--set carrier.kind=stream-drop --set carrier.queue=1024p --set tcp.mtu=1386',
        '--set tcp.rx-buffer=4MiB --set tcp.tx-buffer=512KiB --set tcp.nagle=false',
        '--set tcp.ack-delay=40ms --set tcp.poll-tick=250ms')


def table_vs():
    """The VPN's settings on both stacks: uploads at 36, 90 and 150 ms;
    at 36 ms also a download whose sender (the provider's VM) has 4 MiB
    buffers and no budget, and the upload polled on smoltcp's timers; then
    the requestor on 0.8.1 against a VM on 0.14 with Cubic, both ways."""
    out = []
    for st, extra in [('081', V081), ('014', '')]:
        for r in ['36', '90', '150']:
            out.append((f'VS-{st}-up-r{r}', 'shipped', j(PAIR, f'--set network.delay={DELAY[r]}', L1G, VPN, extra)))
        out.append((f'VS-{st}-down-r36', 'shipped',
                    j(PAIR, '--set network.delay=18ms', L1G, VPN, extra, '--set transfer.0.direction=download',
                      '--set node.1.tcp-buffer=4MiB')))
        out.append((f'VS-{st}-up-timers-r36', 'shipped',
                    j(PAIR, '--set network.delay=18ms', L1G, VPN.replace(' --set tcp.poll-tick=250ms', ''), extra)))
        for loss in ['0.1', '1']:
            out.append((f'VS-{st}-up-r36-l{loss}', 'shipped',
                        j(PAIR, '--set network.delay=18ms', L1G, f'--set network.loss={loss}%', VPN, extra)))
    # The requestor (node a) on 0.8.1, the provider's VM (node b) on 0.14
    # with Cubic and 4 MiB buffers, standing in for the VM's Linux TCP.
    vm = '--set node.0.tcp-stack=0.8.1 --set node.1.tcp-cc=cubic --set node.1.tcp-buffer=4MiB'
    for r in ['36', '90', '150']:
        for d in ['up', 'down']:
            out.append((f'VS-mix-{d}-r{r}', 'shipped',
                        j(PAIR, f'--set network.delay={DELAY[r]}', L1G, VPN, vm,
                          '--set transfer.0.direction=download' if d == 'down' else '')))
    return out


def table_vbw():
    """Table B's stream cells with default windows (shipped build, 1.25 MB
    TCP buffers), on both versions: TCP's round trip stays near the path's,
    so 0.8.1's retransmission timeout is short."""
    out = []
    for st, extra in [('081', V081), ('014', '')]:
        for r in ['36', '90']:
            for loss in ['0.1', '1']:
                for q in ['cubic', 'bbr']:
                    out.append((f'VBW-{st}-stream-q{q}-r{r}-l{loss}', 'shipped',
                                j(PAIR, f'--set network.delay={DELAY[r]}', L1G, f'--set network.loss={loss}%',
                                  '--set tcp.buffer=1250000', f'--set quic.cc={q}', '--set carrier.kind=stream',
                                  '--set tcp.cc=none', extra)))
    return out


# Cells where 0.8.1 retransmitted after timeouts or stalled, again with the
# timer fix of the fork's branch ya-smoltcp-timer-fix (table VT) and with
# all three fixes of patches/ (timer, assembler, retransmit; table VFX).
TIMERFIX = [f'A-datagram-large-1g-r{r}-bm' for r in ['36', '90']]
TIMERFIX += [f'B-{c}-q{q}-tnone-r90-l{loss}' for c in ['stream-drop', 'datagram'] for q in ['cubic', 'bbr']
             for loss in ['0.01', '0.1', '1']]
TIMERFIX += ['B-ge-datagram-qbbr-tnone-r90', 'C-drop1024-qcubic-tnone-l0', 'C-drop1024-qbbr-tnone-l0.1',
             'C-drop8192-qcubic-tnone-l0.1']
# The cells where 0.8.1 stalled with its reassembly buffer full, and two
# where it made no progress after timeouts, again with the assembler fix
# alone (table VAF).
ASMFIX = ['A-datagram-large-1g-r36-bm', 'A-datagram-large-1g-r90-bs', 'A-datagram-large-1g-r90-bm',
          'A-datagram-large-1g-r90-bl', 'A-datagram-large-1g-r150-bm', 'B-datagram-qbbr-tnone-r90-l0.1',
          'B-datagram-qbbr-tnone-r90-l1']


def _fixed(prefix, ids, build_suffix):
    out = []
    for t in [table_a, table_b, table_c, table_vs]:
        for cid, build, cell in t():
            if cid in ids:
                extra = '' if cid.startswith('VS-') else V081
                out.append((f'{prefix}-{cid}', f'{build}-{build_suffix}', j(cell, extra)))
    return out


def table_vt():
    """0.8.1 cells again on the timer-fix build."""
    return _fixed('Vtf', TIMERFIX, 'timerfix')


def table_vaf():
    """0.8.1 cells again on the assembler-fix build."""
    return _fixed('Vaf', ASMFIX, 'asmfix')


def table_vfx():
    """0.8.1 cells again with the timer, assembler and retransmit fixes."""
    return _fixed('Vfx', TIMERFIX, 'fixes')


TABLES = {'A': table_a, 'B': table_b, 'Bs': table_bs, 'C': table_c, 'D': table_d, 'E': table_e, 'F': table_f,
          'G': table_g, 'VA': table_va, 'VB': table_vb, 'VC': table_vc, 'VD': table_vd, 'VE': table_ve,
          'VF': table_vf, 'VG': table_vg, 'VM': table_vm, 'VS': table_vs, 'VT': table_vt,
          'VAF': table_vaf, 'VFX': table_vfx, 'VBW': table_vbw}


def runs_of(path):
    runs = OrderedDict()
    if not os.path.exists(path):
        return runs
    for line in open(path):
        line = line.strip()
        if line.startswith('{'):
            v = json.loads(line)
            if v.get('kind') in (None, 'run'):
                runs.setdefault(v['label'], []).append(v)
    return runs


def run(args):
    bins = dict(b.split('=', 1) for b in args.bin)
    have = {k: len(v) for k, v in runs_of(args.results).items()}
    for cid, build, cell in TABLES[args.table]():
        missing = args.repeat - have.get(cid, 0)
        if missing <= 0:
            continue
        if build not in bins:
            print(f'{cid}: no --bin {build}=PATH, skipped', file=sys.stderr)
            continue
        cmd = [bins[build]] + shlex.split(cell) + ['--repeat', str(missing), '--label', cid]
        if args.cpus:
            cmd = ['taskset', '-c', args.cpus] + cmd
        print(f'{cid} ({build}, {missing} runs)', file=sys.stderr, flush=True)
        with open(args.results, 'a') as out:
            code = subprocess.call(cmd, stdout=out, stderr=subprocess.DEVNULL if args.quiet else None)
        if code not in (0, 3):
            print(f'{cid}: exit {code}', file=sys.stderr)


# Summary columns: name -> function of one run's JSON.
def _conns(v):
    return v.get('connections', [])


def _raw(v):
    return 'flows' in v and 'mode' not in v


def _snd(v, key):
    return sum((c.get('sender') or {}).get(key, 0) for c in _conns(v))


def _rcv(v, key):
    return sum((c.get('receiver') or {}).get(key, 0) for c in _conns(v))


def _rtt(v, q):
    c = _conns(v)
    return ((c[0].get('sender') or {}).get('rtt_ms') or {}).get(q) if c else None


def _req(v, key):
    for t in v.get('transfers', []):
        if t.get('kind') == 'requests':
            return (t.get('requests') or {}).get(key)
    return None


def _dgram(v, key):
    ds = [p.get('datagrams_dropped') for p in v.get('pairs', [])]
    return sum(d[key] for d in ds if d) if any(ds) else None


COLUMNS = OrderedDict([
    ('steady', lambda v: v['steady_mib_s'] if _raw(v) else v['total']['steady_mib_s']),
    ('avg', lambda v: v['avg_mib_s'] if _raw(v) else v['total']['avg_mib_s']),
    ('ramp_s', lambda v: v.get('ramp_up_s') if _raw(v) else _conns(v)[0].get('ramp_s')),
    ('cores', lambda v: v['cpu']['cores']),
    ('cpu_s_gib', lambda v: v['cpu']['cores'] * v['config']['secs'] / (v['bytes'] / 2**30) if _raw(v)
     else v['cpu']['cpu_s_per_gib']),
    ('retx', lambda v: None if _raw(v) else _snd(v, 'retransmits')),
    ('fast', lambda v: None if _raw(v) else _snd(v, 'fast_retransmits')),
    ('rto', lambda v: None if _raw(v) else _snd(v, 'rto_events')),
    ('fast_missed', lambda v: None if _raw(v) else _snd(v, 'fast_retransmits_missed')),
    ('dupacks', lambda v: None if _raw(v) else _snd(v, 'dup_acks_in')),
    ('ooo', lambda v: None if _raw(v) else _rcv(v, 'ooo_segments_in')),
    ('stalls', lambda v: None if _raw(v) else sum(c['stalls'] for c in _conns(v))),
    ('stall_ms', lambda v: None if _raw(v) else max([c['stall_max_ms'] for c in _conns(v)] or [0])),
    ('retx_mib', lambda v: None if _raw(v) else _snd(v, 'retransmitted_bytes') / 2**20),
    ('dup_mib', lambda v: None if _raw(v) else _rcv(v, 'dup_bytes_in') / 2**20),
    ('rtt50', lambda v: v['rtt_ms'] if _raw(v) else _rtt(v, 'p50')),
    ('rtt99', lambda v: None if _raw(v) else _rtt(v, 'p99')),
    ('quic_lost', lambda v: v['flows'][0]['quic_client']['lost_packets'] if _raw(v)
     else sum(p['quic']['lost_packets'] for p in v['pairs'])),
    ('carrier_drops', lambda v: None if _raw(v)
     else sum(c['out_queue']['dropped'] for p in v['pairs'] for c in p['carrier'])),
    ('dg_unsent', lambda v: _dgram(v, 'unsent')),
    ('dg_lost', lambda v: _dgram(v, 'lost')),
    ('jain', lambda v: v.get('jain_steady') if _raw(v) else v['total']['jain_transfers']),
    ('jain_conns', lambda v: v.get('jain_steady') if _raw(v) else v['total']['jain_connections']),
    ('peak_rss_mib', lambda v: v['memory']['peak_rss'] / 2**20),
    ('req_p50', lambda v: _req(v, 'p50_ms')),
    ('req_p99', lambda v: _req(v, 'p99_ms')),
    ('req_max', lambda v: _req(v, 'max_ms')),
    ('valid', lambda v: int(bool(v.get('valid')))),
    ('complete', lambda v: int(bool(v.get('complete', v.get('valid'))))),
])
DEFAULT = ['steady', 'avg', 'ramp_s', 'cores', 'cpu_s_gib', 'retx', 'rto', 'stalls', 'rtt50', 'valid']


def fmt(x):
    if abs(x) >= 100:
        return f'{x:.0f}'
    if abs(x) >= 10:
        return f'{x:.1f}'
    return f'{x:.2f}'


def cell_text(runs, col):
    vals = []
    for v in runs:
        try:
            x = COLUMNS[col](v)
        except (KeyError, IndexError, TypeError, ZeroDivisionError):
            x = None
        if x is not None:
            vals.append(float(x))
    if not vals:
        return '-'
    if col in ('valid', 'complete'):
        return f'{int(sum(vals))}/{len(vals)}'
    med, lo, hi = statistics.median(vals), min(vals), max(vals)
    return fmt(med) if lo == hi else f'{fmt(med)} ({fmt(lo)}-{fmt(hi)})'


def summary(args):
    cols = args.columns or DEFAULT
    print('| cell | runs | ' + ' | '.join(cols) + ' |')
    print('|---|---|' + '---|' * len(cols))
    for cid, rs in runs_of(args.results).items():
        if args.prefix and not cid.startswith(args.prefix):
            continue
        print(f'| {cid} | {len(rs)} | ' + ' | '.join(cell_text(rs, c) for c in cols) + ' |')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest='cmd', required=True)
    c = sub.add_parser('cells')
    c.add_argument('table', choices=TABLES)
    r = sub.add_parser('run')
    r.add_argument('table', choices=TABLES)
    r.add_argument('results')
    r.add_argument('--repeat', type=int, default=3)
    r.add_argument('--cpus', help='taskset CPU list for every run')
    r.add_argument('--bin', action='append', default=[], metavar='BUILD=PATH')
    r.add_argument('--quiet', action='store_true', help='discard the summaries on stderr')
    s = sub.add_parser('summary')
    s.add_argument('results')
    s.add_argument('--prefix')
    s.add_argument('columns', nargs='*', metavar='COLUMN', help=', '.join(COLUMNS))
    args = p.parse_args()
    if args.cmd == 'cells':
        for cid, build, cell in TABLES[args.table]():
            print(f'{cid}|{build}|{cell}')
    elif args.cmd == 'run':
        run(args)
    else:
        unknown = [c for c in args.columns if c not in COLUMNS]
        if unknown:
            p.error(f'unknown columns {unknown}; known: {", ".join(COLUMNS)}')
        summary(args)


if __name__ == '__main__':
    main()
