#!/usr/bin/env python3
"""The measurement matrix of docs/tcp-over-quic-results.md and
docs/smoltcp-versions.md.

    matrix.py cells TABLE
        prints the cells of a table (A, B, Bs, C, D, E, F, G; VA to VG, VBW,
        VM, VS, VT, VAF and VFX of docs/smoltcp-versions.md; KD, KC, KS,
        K1 to K8, K3L and K5X of docs/kernel-tcp-over-quic.md; DR, DW, DM,
        DT, DB, DL, DX, DS, DA, DZ, DO and DY of docs/datagram-carrier.md),
        one per line:
        `ID|BUILD|ARGUMENTS`, and for a kernel cell `|NAMESPACE SETTINGS`
    matrix.py run TABLE RESULTS [--repeat 3] [--cpus 0,2,4] --bin BUILD=PATH ...
        runs the cells one at a time, from the repository root, appending
        the JSON lines to RESULTS (label = cell id); cells that already have
        REPEAT runs there are skipped, so an interrupted table resumes
    matrix.py summary RESULTS [--prefix ID] [COLUMN ...]
        per cell the median of its runs and the range, as a Markdown table

The tables of docs/multi-connection.md (MC, REF, M1 to M4KS) run on GitHub's
runners (.github/workflows/measure.yml), split into shards:

    matrix.py cells-json [--tables T,...] [--filter REGEX] [--threads N]
        the cells as JSON (id, table, build, arguments, namespace
        settings, estimated seconds per run)
    matrix.py plan [--tables ...] [--filter ...] [--runs R] --shards N
        [--github-output FILE]
        the shards that have work (`shards=[...]` to FILE) and a Markdown
        overview (cells, runs, runner minutes per table and shard)
    matrix.py shard I N --out DIR --bin BUILD=PATH ... [--tables ...]
        [--filter ...] [--runs R] [--threads N] [--no-ref] [--list]
        runs shard I of N, one run per process and one at a time, between
        reference runs (table REF) at its start and end: DIR/results.jsonl
        (one JSON line per run, with its cell, repetition and shard),
        DIR/runner.json, DIR/logs/. Repetition k of a cell goes to shard
        (crc32(id) + k * max(1, N // R)) mod N: the same for a given N
        whatever the filter, the repetitions of a cell on different shards.
        Kernel cells need the namespaces (kernel-netns.sh up 2, GP2PK_DIR);
        their settings are set before each cell, every one of them.
    matrix.py collect --in DIR --out DIR [--tables ...] [--filter ...]
        [--runs R] [--shards N]
        merges the shards' results (DIR/*/results.jsonl) into
        OUT/merged.jsonl (without the per-second series, which stay in the
        shards' files), prints the tables as Markdown with the missing and
        failed runs, shards whose reference runs deviate and runs limited by
        the runner's CPU

Builds: `shipped` and `patched` are smoltcp-experiments built from this
repository and with large-window QUIC (docs/simulated-network.md, section
5); `asm32` and `smol` are the patched build with smoltcp variants (32
assembler segments; also SACK recovery and a settable minimum RTO, the
`tcp.sack-recovery` and `tcp.min-rto` keys: with
patches/smoltcp-0.14.0-sack-recovery-2.diff for the D tables and KD, the
first version of the patch for the earlier ones and for `smolorig`, table
DO);
`raw-shipped` and `raw-patched`
are golem-p2p-sim of the same builds, plain QUIC streams for comparison;
`timerfix` and `patched-timerfix` are the first two with ya-smoltcp
replaced by its timer-fix branch (table VT), `asmfix` and `patched-asmfix`
with ya-smoltcp's assembler fix (table VAF), `fixes` and `patched-fixes`
with the timer, assembler and retransmit fixes (table VFX; patches/). Cells
of a build without `--bin` are skipped.

The K tables need `shipped` and `patched` built with `--features kernel`,
GP2PK_DIR set and the namespaces up (`kernel-netns.sh up 2 --bin ...`);
before each kernel cell `run` sets the namespaces through kernel-netns.sh
(root)."""

import argparse
import glob
import json
import os
import platform
import re
import shlex
import statistics
import subprocess
import sys
import time
import zlib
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


# docs/kernel-tcp-over-quic.md: Linux's TCP on one or both ends
# (`tcp.stack = "kernel"`, a build with `--features kernel`, the namespaces
# of kernel-netns.sh). A kernel cell has a fourth part: the namespaces'
# settings, applied with `kernel-netns.sh set all defaults SETTINGS` before
# it runs. Node a (node 0) is the client, b (node 1) the server; `s2k`:
# smoltcp 0.14 on a sends to the kernel on b; `k2s`: the kernel on a sends
# to smoltcp on b; `k2k`: the kernel on both.
KDIRS = {'s2k': '--set node.1.tcp-stack=kernel', 'k2s': '--set node.0.tcp-stack=kernel',
         'k2k': '--set tcp.stack=kernel'}
# The TUN device's queue: 10000 packets instead of its default 500. The
# kernel orphans a packet when it enters a TUN device, so TCP Small Queues
# do not limit what a socket puts there and a burst of more packets than
# the queue holds is dropped; in a VM, virtio-net holds the packets until
# the host took them and TCP Small Queues keep the device's queue short.
# The deep queue stands in for that; table K4q and the `tql500` cells of K1
# show the TUN's own default.
KQ = 'txqueuelen=10000'
# The kernel's buffers: this kernel's defaults (tcp_rmem max 32 MiB,
# tcp_wmem max 4 MiB), or both raised to 64 MiB.
KBUF = {'kdef': KQ, 'kbig': j(KQ, 'rmem=4096,131072,67108864 wmem=4096,16384,67108864')}
# The VM of a provider as ya-runtime-vm starts it: virtio-net's queue
# discipline (pfifo_fast) and the VPN's MTU (the deep queue as above).
KVM = j(KQ, 'qdisc=pfifo_fast mtu=1386')


def table_kc():
    """Two smoltcp cells of table A again with the kernel build (controls)."""
    return [(f'KC-{c}', b, cell) for c, b, cell in _cell(table_a, 'A-stream-def-1g-r90-bm')
            + _cell(table_a, 'A-stream-large-1g-r90-bm')]


def table_k1():
    """One connection, no loss, stream carrier: each direction, default
    and 32 MiB QUIC windows, the kernel's buffers as they are and raised."""
    out = []
    wins = {'def': ('shipped', '--set tcp.buffer=1250000'), 'large': ('patched', j(LARGE32, '--set tcp.buffer=32MiB'))}
    nets = [(f'1g-r{r}', j(f'--set network.delay={DELAY[r]}', L1G)) for r in ['36', '90', '150']]
    nets.append(('unl-r90', j('--set network.delay=45ms', UNL)))
    for d, da in KDIRS.items():
        for w, (build, wa) in wins.items():
            for kb, ns in KBUF.items():
                for net, na in nets:
                    out.append((f'K1-{d}-{w}-{kb}-{net}', build, j(PAIR, na, wa, da), ns))
    # A kernel sender with the TUN's own queue of 500 packets.
    for d in ['k2k', 'k2s']:
        for w, (build, wa) in wins.items():
            for net, na in nets[:3]:
                out.append((f'K1-{d}-{w}-kbig-tql500-{net}', build, j(PAIR, na, wa, KDIRS[d]),
                            KBUF['kbig'].replace(KQ, 'txqueuelen=500')))
    return out


def table_k2():
    """Random loss on the stream carrier with a kernel sender: 16 MiB
    windows (and default windows kernel to kernel), QUIC's Cubic and BBR."""
    out = []
    for r in ['36', '90']:
        for loss in ['0.01', '0.1', '1']:
            for q in ['cubic', 'bbr']:
                for d in ['k2k', 'k2s']:
                    out.append((f'K2-{d}-large-q{q}-r{r}-l{loss}', 'patched',
                                j(PAIR, f'--set network.delay={DELAY[r]}', L1G, f'--set network.loss={loss}%',
                                  LARGE16, '--set tcp.buffer=16MiB', f'--set quic.cc={q}', KDIRS[d]), KBUF['kbig']))
                if loss != '0.01':
                    out.append((f'K2-k2k-def-q{q}-r{r}-l{loss}', 'shipped',
                                j(PAIR, f'--set network.delay={DELAY[r]}', L1G, f'--set network.loss={loss}%',
                                  '--set tcp.buffer=1250000', f'--set quic.cc={q}', KDIRS['k2k']), ''))
    return out


def table_k3(rtts=('36', '90')):
    """The datagram carrier with the kernel's TCP (Cubic): each direction,
    no loss, 0.1 and 1 %, QUIC's Cubic and BBR."""
    out = []
    for r in rtts:
        for loss in ['0', '0.1', '1']:
            for q in ['cubic', 'bbr']:
                for d in ['k2k', 's2k', 'k2s']:
                    out.append((f'K3-{d}-q{q}-r{r}-l{loss}', 'patched',
                                j(PAIR, f'--set network.delay={DELAY[r]}', L1G,
                                  f'--set network.loss={loss}%' if loss != '0' else '', LARGE16,
                                  '--set tcp.buffer=16MiB', f'--set quic.cc={q}', '--set carrier.kind=datagram',
                                  '--set tcp.cc=cubic', KDIRS[d]), KBUF['kbig']))
    return out


def table_k3l():
    """Table K3 at 150 ms."""
    return table_k3(('150',))


def table_k4():
    """A kernel sender into a dropping queue of 64, 1024 and 8192 packets
    against the stream's back-pressure (90 ms, 16 MiB windows); then the
    device's queue under back-pressure: queue discipline and length."""
    out = []
    for loss, q in [('0', 'cubic'), ('0.1', 'bbr')]:
        for car, queue in [('stream', None), ('stream-drop', 64), ('stream-drop', 1024), ('stream-drop', 8192)]:
            name = car if queue is None else f'drop{queue}'
            out.append((f'K4-k2k-{name}-q{q}-l{loss}', 'patched',
                        j(PAIR, '--set network.delay=45ms', L1G,
                          f'--set network.loss={loss}%' if loss != '0' else '', LARGE16, f'--set quic.cc={q}',
                          f'--set carrier.kind={car}', f'--set carrier.queue={queue}p' if queue else '',
                          KDIRS['k2k']), KBUF['kbig']))
    # Default windows hold the sender back hardest (11 MiB/s at 90 ms).
    for qd in ['fq_codel', 'pfifo_fast', 'noqueue']:
        for ql in [500, 1000, 10000]:
            out.append((f'K4q-k2k-{qd}-tql{ql}', 'shipped',
                        j(PAIR, '--set network.delay=45ms', L1G, KDIRS['k2k']),
                        j(KBUF['kbig'], f'qdisc={qd}', f'txqueuelen={ql}')))
    return out


def table_k5():
    """The VPN as shipped with the kernel as the provider's VM (node b),
    then the proposal's changes one by one, both directions."""
    steps = [('ship', 'shipped', ''),
             ('bp', 'shipped', '--set carrier.kind=stream --set carrier.queue=256KiB'),
             ('win', 'patched', j('--set carrier.kind=stream --set carrier.queue=256KiB', LARGE16,
                                  '--set tcp.tx-buffer=16MiB --set tcp.rx-buffer=16MiB')),
             ('bbr', 'patched', j('--set carrier.kind=stream --set carrier.queue=256KiB', LARGE16,
                                  '--set tcp.tx-buffer=16MiB --set tcp.rx-buffer=16MiB --set quic.cc=bbr')),
             ('014', 'patched', j('--set carrier.kind=stream --set carrier.queue=256KiB', LARGE16,
                                  '--set tcp.tx-buffer=16MiB --set tcp.rx-buffer=16MiB --set quic.cc=bbr',
                                  '--set node.0.tcp-stack=0.14'))]
    # The VM's VPN interface has MTU 1220 (ya-runtime-vm), so both ends
    # send segments of 1180 bytes: as shipped again with that MTU.
    steps.append(('ship1220', 'shipped', '--set tcp.mtu=1220'))
    # As shipped, but the requestor on smoltcp 0.14 (which offers SACK).
    steps.append(('ship014', 'shipped', '--set node.0.tcp-stack=0.14'))
    vm = '--set node.0.tcp-stack=0.8.1 --set node.1.tcp-stack=kernel'
    out = []
    for st, build, extra in steps:
        ns = KVM.replace('mtu=1386', 'mtu=1220') if st == 'ship1220' else KVM
        for d in ['up', 'down']:
            for r in ['36', '90', '150']:
                out.append((f'K5-{st}-{d}-r{r}', build,
                            j(PAIR, f'--set network.delay={DELAY[r]}', L1G, VPN, vm, extra,
                              '--set transfer.0.direction=download' if d == 'down' else ''), ns))
    # Beside the steps: the download of `win` with the VM's send buffer
    # allowed to grow to 64 MiB (tcp_wmem; 4 MiB by default).
    for r in ['36', '90', '150']:
        out.append((f'K5-winwmem-down-r{r}', 'patched',
                    j(PAIR, f'--set network.delay={DELAY[r]}', L1G, VPN, vm, steps[2][2],
                      '--set transfer.0.direction=download'), j(KVM, 'wmem=4096,16384,67108864')))
    return out


def table_k6():
    """1, 4 and 16 parallel connections, one stream and a stream per
    connection (as table D)."""
    out = []
    for loss, q in [('0', 'cubic'), ('0.1', 'bbr')]:
        for n in [1, 4, 16]:
            for d in ['k2k', 's2k']:
                for name, extra in [('stream', ''), ('perconn', '--set carrier.lanes=per-connection')]:
                    out.append((f'K6-{d}-{name}-n{n}-l{loss}', 'patched',
                                j(PAIR, '--set network.delay=45ms', L1G,
                                  f'--set network.loss={loss}%' if loss != '0' else '', LARGE16,
                                  f'--set tcp.buffer={16 // n}MiB', f'--set quic.cc={q}', extra,
                                  f'--set transfer.0.connections={n}', '--set run.stall=100ms', KDIRS[d]),
                                KBUF['kbig']))
    return out


def table_k7():
    """Requests beside a bulk upload, kernel to kernel (as table F)."""
    out = []
    for cid, build, cell in table_f():
        if 'datagram' in cid:
            continue
        out.append((f'K7-{cid[2:]}', build, j(cell, KDIRS['k2k']), KBUF['kbig']))
    return out


def _kpath(size, tql):
    """Namespace settings for a kernel end sized to the path: a receive
    buffer of twice the path (the window is about half the buffer with the
    segments of 1109 to 1448 bytes a TUN device gives) and room to send it
    (the send buffer also holds the segments in flight, at their memory
    size)."""
    b = int(size[:-3]) << 20
    return f'txqueuelen={tql} rmem=4096,131072,{2 * b} wmem=4096,16384,{4 * b}'


# Table KD: one TCP connection with a kernel end, the datagram carrier
# against the stream carrier. smoltcp ends: `a` as it is (0.14, `cc =
# none`, build `patched`) and `c`, "chosen" in docs/datagram-carrier.md
# (32 assembler segments and the SACK-recovery patch, build `smol`).
# Buffers: `path` (both ends sized to the path) or `kdef` (the kernel's
# defaults; smoltcp 32 MiB). Large QUIC windows; QUIC's Cubic and a TUN
# queue of 10000 packets unless a cell says otherwise.
KDNETS = {'1g-r36': ('36', L1G), '1g-r90': ('90', L1G), '1g-r150': ('150', L1G),
          '100m-r90': ('90', '--set network.rate=100mbit --set network.queue=4MiB')}
KDPATH = {'1g-r36': '9MiB', '1g-r90': '15MiB', '1g-r150': '22MiB', '100m-r90': '6MiB'}
KDPAIRS = {'k2k': ('patched', '--set tcp.stack=kernel'),
           'a2k': ('patched', '--set node.1.tcp-stack=kernel'),
           'k2a': ('patched', '--set node.0.tcp-stack=kernel'),
           'c2k': ('smol', '--set node.1.tcp-stack=kernel --set tcp.sack-recovery=true'),
           'k2c': ('smol', '--set node.0.tcp-stack=kernel --set tcp.sack-recovery=true')}
KDCARS = {'stream': '', 'dgram': '--set carrier.kind=datagram'}


def _kdcell(cid, car, pair, buf, net, *extra, tql=10000):
    rtt, link = KDNETS[net]
    build, pa = KDPAIRS[pair]
    smol_buf = KDPATH[net] if buf == 'path' else '32MiB'
    ns = _kpath(KDPATH[net], tql) if buf == 'path' else f'txqueuelen={tql}'
    return (cid, build, j(PAIR, f'--set network.delay={DDELAY[rtt]}', link, LARGE32, KDCARS[car],
                          f'--set tcp.buffer={smol_buf}', '--set run.series=true', pa, *extra), ns)


def table_kd():
    """One TCP connection with the kernel at one or both ends: the
    datagram carrier against the stream on a clean path (four links, two
    buffer sizes); back-pressure towards a kernel sender (TUN queue
    length, dropping instead of waiting); a slow reading application;
    random loss (secondary); a few cells with QUIC's BBR (reference); a
    slow reader below TCP (the receiving carrier)."""
    out = []
    for net in KDNETS:
        for buf in ['path', 'kdef']:
            for car, pairs in [('dgram', ['k2k', 'c2k', 'k2c', 'a2k', 'k2a']), ('stream', ['k2k', 'a2k', 'k2a'])]:
                for pair in pairs:
                    out.append(_kdcell(f'KD-{car}-{pair}-{buf}-{net}', car, pair, buf, net))
    # Back-pressure towards a kernel sender: the TUN queue's length
    # (10000 in the cells above), the carrier dropping instead of waiting,
    # QUIC's datagram send buffer at 256 KiB.
    drop = '--set carrier.kind=datagram-drop --set carrier.queue='
    sb = '--set quic.datagram-send-buffer=256KiB'
    for net in ['1g-r36', '1g-r90', '100m-r90']:
        for mode, car, extra, tql in [('wait-tql500', 'dgram', '', 500),
                                      ('wait-tql1000', 'dgram', '', 1000),
                                      ('wait-sb256k-tql1000', 'dgram', sb, 1000),
                                      ('wait-sb256k-tql10000', 'dgram', sb, 10000),
                                      ('drop64-tql1000', 'dgram', drop + '64p', 1000),
                                      ('drop1024-tql1000', 'dgram', drop + '1024p', 1000),
                                      ('drop64-tql10000', 'dgram', drop + '64p', 10000),
                                      ('drop1024-tql10000', 'dgram', drop + '1024p', 10000),
                                      ('drop8192-tql10000', 'dgram', drop + '8192p', 10000),
                                      ('stream-tql500', 'stream', '', 500),
                                      ('stream-tql1000', 'stream', '', 1000)]:
            out.append(_kdcell(f'KD-bp-{mode}-{net}', car, 'k2k', 'path', net, extra, tql=tql))
    for net in ['1g-r36', '1g-r90']:
        for car, pair in [('dgram', 'k2k'), ('dgram', 'c2k'), ('stream', 'k2k'), ('stream', 'a2k')]:
            out.append(_kdcell(f'KD-read-{car}-{pair}-{net}', car, pair, 'path', net,
                               '--set transfer.0.read-rate=200mbit'))
    for net in ['1g-r36', '1g-r90']:
        for loss in ['0.1', '1']:
            for car, pair in [('dgram', 'k2k'), ('dgram', 'c2k'), ('dgram', 'k2c'), ('stream', 'k2k')]:
                out.append(_kdcell(f'KD-loss-{car}-{pair}-qcubic-{net}-l{loss}', car, pair, 'path', net,
                                   f'--set network.loss={loss}%'))
        for car, pair in [('dgram', 'k2k'), ('dgram', 'c2k'), ('stream', 'k2k')]:
            out.append(_kdcell(f'KD-loss-{car}-{pair}-qbbr-{net}-l0.1', car, pair, 'path', net,
                               '--set network.loss=0.1%', '--set quic.cc=bbr'))
    for car, buf, net in [('dgram', 'path', '1g-r36'), ('dgram', 'path', '1g-r90'), ('dgram', 'kdef', '1g-r90'),
                          ('stream', 'path', '1g-r90')]:
        out.append(_kdcell(f'KD-bbr-{car}-k2k-{buf}-{net}', car, 'k2k', buf, net, '--set quic.cc=bbr'))
    # A slow reader below TCP: the receiving carrier takes datagrams from
    # QUIC no faster than this (docs/datagram-carrier.md, table DB).
    for rr, pairs in [('200mbit', ['k2k', 'c2k', 'k2c']), ('500mbit', ['k2k'])]:
        for pair in pairs:
            out.append(_kdcell(f'KD-cread{rr[:-4]}-dgram-{pair}-1g-r36', 'dgram', pair, 'path', '1g-r36',
                               f'--set carrier.read-rate={rr}'))
    return out


def table_k5x():
    """The cells of K5 beside the chain: the VM's VPN MTU (1220) and
    `win` with the VM's send buffer raised."""
    return [c for c in table_k5() if c[0].startswith(('K5-ship1220-', 'K5-winwmem-'))]


def table_ks():
    """A spot check of K1, K2 and K5 with later builds."""
    want = ['K1-k2k-large-kbig-1g-r90', 'K2-k2k-large-qbbr-r36-l0.1', 'K5-ship-down-r36']
    return [c for t in (table_k1, table_k2, table_k5) for c in t() if c[0] in want]


def table_k8():
    """The MTU of the TUN devices, kernel to kernel (as table G)."""
    return [(f'K8-mtu{mtu}-1g', 'patched',
             j(PAIR, '--set network.delay=45ms', L1G, LARGE32, f'--set tcp.mtu={mtu}', KDIRS['k2k']),
             j(KBUF['kbig'], f'mtu={mtu}'))
            for mtu in [1400, 1500, 9000, 65535]]


# docs/datagram-carrier.md: one TCP connection on the datagram carrier,
# smoltcp 0.14 without congestion control, with the carrier's back-pressure,
# 32 assembler segments and the SACK-recovery patch (`chosen`, build
# `smol`), against the stream carrier (`stream`) and the datagram carrier
# as it is (`asis`: the pinned smoltcp). All with large QUIC windows (build
# `patched`); QUIC's Cubic unless a cell says otherwise.
DG = '--set carrier.kind=datagram'
DCONF = {'stream': ('patched', ''), 'asis': ('patched', DG),
         'chosen': ('smol', j(DG, '--set tcp.sack-recovery=true'))}
LARGE64 = '--set quic.stream-window=64MiB --set quic.send-window=256MiB'
DDELAY = {'5': '2500us', '20': '10ms', '36': '18ms', '90': '45ms', '150': '75ms', '250': '125ms'}
# A TCP buffer sized to the path: 1 Gbit/s times the round trip, plus the
# link's 4 MiB queue, rounded up to a MiB.
PATHBUF = {'5': '5MiB', '20': '7MiB', '36': '9MiB', '90': '15MiB', '150': '22MiB', '250': '34MiB'}


def _dcell(cid, conf, *extra, buf='32MiB', rtt='90', net=L1G):
    """A cell of the D tables: configuration `conf` (DCONF, or `chosen`
    with a minimum RTO as `chosen200`), TCP buffer, round trip, link."""
    rto = None
    if conf.startswith('chosen') and conf != 'chosen':
        rto, conf = conf[len('chosen'):], 'chosen'
    build, ca = DCONF[conf]
    mib = 64 if buf.endswith('MiB') and int(buf[:-3]) > 32 else 32
    return (cid, build, j(PAIR, f'--set network.delay={DDELAY[rtt]}', net, LARGE64 if mib > 32 else LARGE32, ca,
                          f'--set tcp.buffer={buf}', f'--set tcp.min-rto={rto}ms' if rto else '', *extra))


CONFS3 = ['stream', 'asis', 'chosen']


def table_dr():
    """Round trip: 5 to 250 ms at 1 Gbit/s, TCP buffer 32 MiB and sized
    to the path."""
    return [_dcell(f'DR-{c}-r{r}-b{b}', c, buf='32MiB' if b == '32' else PATHBUF[r], rtt=r)
            for r in DDELAY for b in ['32', 'path'] for c in CONFS3]


def table_dw():
    """The TCP buffer against the path at 36 and 90 ms (32 MiB: table
    DR)."""
    return [_dcell(f'DW-{c}-r{r}-b{b}', c, buf=b, rtt=r)
            for r in ['36', '90'] for b in ['1250000', '4MiB', '8MiB', '16MiB', '64MiB'] for c in CONFS3]


def table_dm():
    """The datagram carrier's MTU: 576, 1000, 1161 (the largest datagram
    in a QUIC packet of 1200 bytes, QUIC's minimum MTU) and the path's
    (after MTU discovery; also with black-hole detection off, through
    QUIC's minimum MTU, and with oversized packets on a stream); a link
    with a 9000-byte MTU; a link whose MTU falls mid-transfer; the path's
    MTU under 1 % loss."""
    out = []
    path = '--set carrier.mtu=path'
    pol = {'576': '--set tcp.mtu=576', '1000': '--set tcp.mtu=1000', '1161': '', 'path': path,
           'path-minmtu': j(path, '--set quic.min-mtu=1452'),
           'path-stream': j(path, '--set carrier.oversized=stream')}
    for r in ['36', '90']:
        for m, a in pol.items():
            out.append(_dcell(f'DM-chosen-mtu{m}-r{r}', 'chosen', a, rtt=r))
    jumbo = '--set network.mtu=9000 --set quic.mtu-upper-bound=8952 --set tcp.mtu=9000'
    out.append(_dcell('DM-chosen-jumbo-r90', 'chosen', jumbo, pol['path-minmtu']))
    out.append(_dcell('DM-stream-jumbo-r90', 'stream', jumbo))
    # The link's MTU falls from 1500 to 1400 8 s after the simulator starts
    # (about 6.5 s into the transfer).
    fall = "--set 'network.mtu-step={ at = \"8s\", mtu = 1400 }'"
    for m in ['1161', 'path', 'path-minmtu', 'path-stream']:
        out.append(_dcell(f'DM-fall-mtu{m}-r90', 'chosen', fall, pol[m]))
    out.append(_dcell('DM-fall-stream-r90', 'stream', fall))
    for m in ['1161', 'path', 'path-minmtu', 'path-stream']:
        out.append(_dcell(f'DM-loss-mtu{m}-r90-l1', 'chosen', '--set network.loss=1%', pol[m]))
    # At 1 % QUIC's Cubic carries almost nothing (section 6); 0.1 %:
    for m in ['1161', 'path', 'path-minmtu']:
        out.append(_dcell(f'DM-loss-mtu{m}-r90-l0.1', 'chosen', '--set network.loss=0.1%', pol[m]))
    return out


def table_dt():
    """The minimum RTO: 1 s (smoltcp's), 500, 200 and 100 ms, clean and
    0.1 % loss."""
    return [_dcell(f'DT-rto{ms}-r{r}-l{loss}', 'chosen' if ms == '1000' else f'chosen{ms}',
                   f'--set network.loss={loss}%' if loss != '0' else '', rtt=r)
            for r in ['36', '90'] for loss in ['0', '0.1'] for ms in ['1000', '500', '200', '100']]


SLOW = '--set network.rate=20mbit --set network.queue=256KiB'


def table_db():
    """The buffers TCP waits on: QUIC's datagram send buffer and the
    carrier queue, on the fast path and on a 20 Mbit/s link; the datagram
    receive buffer with a slow reader."""
    out = []
    links = {'fast': L1G, 'slow': SLOW}
    for ln, la in links.items():
        for sb in ['64KiB', '256KiB', '1MiB', '4MiB']:
            out.append(_dcell(f'DB-chosen-sb{sb}-{ln}', 'chosen', f'--set quic.datagram-send-buffer={sb}', net=la))
        for cq in ['16KiB', '64KiB']:
            out.append(_dcell(f'DB-chosen-cq{cq}-{ln}', 'chosen', f'--set carrier.queue={cq}', net=la))
    for rr in ['200m', '500m']:
        for rb in ['1250000', '8MiB']:
            out.append(_dcell(f'DB-chosen-read{rr}-rb{rb}', 'chosen', f'--set carrier.read-rate={rr}bit',
                              f'--set quic.datagram-receive-buffer={rb}', rtt='36'))
    # The same slow reader with smoltcp's own congestion control.
    out.append(_dcell('DB-chosen-read200m-rb1250000-tcubic', 'chosen', '--set carrier.read-rate=200mbit',
                      '--set quic.datagram-receive-buffer=1250000', '--set tcp.cc=cubic', rtt='36'))
    return out


def table_dl():
    """The link at 90 ms: 100 Mbit/s, 10 Gbit/s and unlimited (1 Gbit/s:
    table DR); queues of 1 and 16 MiB at 1 Gbit/s."""
    nets = {'100m': '--set network.rate=100mbit --set network.queue=4MiB',
            '10g': '--set network.rate=10gbit --set network.queue=4MiB', 'unl': UNL,
            'q1m': '--set network.rate=1gbit --set network.queue=1MiB',
            'q16m': '--set network.rate=1gbit --set network.queue=16MiB'}
    return [_dcell(f'DL-{c}-{n}', c, net=na) for n, na in nets.items() for c in CONFS3]


def table_dx():
    """60 s transfers; and chosen at 36 ms with 4 tokio worker threads."""
    return [_dcell(f'DX-{c}-r{r}', c, '--set transfer.0.duration=60s', rtt=r) for r in ['36', '90'] for c in CONFS3] + [
        _dcell('DX-chosen-r36-t4', 'chosen', '--set transfer.0.duration=60s', '--set run.threads=4', rtt='36')]


def table_ds():
    """The time to deliver 1 MiB to 1 GiB (`deliver_s`)."""
    return [_dcell(f'DS-{c}-{a}-r{r}', c, f'--set transfer.0.amount={a}', '--set transfer.0.duration=60s', rtt=r)
            for r in ['36', '90'] for a in ['1MiB', '10MiB', '100MiB', '1GiB'] for c in ['stream', 'chosen']]


def table_da():
    """Download against upload; the delayed ACK (10 ms: table DR)."""
    out = []
    for c in ['stream', 'chosen']:
        for d in ['upload', 'download']:
            out.append(_dcell(f'DA-{c}-{d}', c, f'--set transfer.0.direction={d}'))
    for ad in ['off', '40ms']:
        out.append(_dcell(f'DA-chosen-ack{ad}', 'chosen', f'--set tcp.ack-delay={ad}'))
    return out


def table_dz():
    """Random loss, QUIC's Cubic and BBR."""
    return [_dcell(f'DZ-{c}-q{q}-r{r}-l{loss}', c, f'--set network.loss={loss}%', f'--set quic.cc={q}', rtt=r)
            for r in ['36', '90'] for loss in ['0.01', '0.1', '1'] for q in ['cubic', 'bbr']
            for c in ['stream', 'chosen', 'chosen200']]


def table_do():
    """The first version of the SACK-recovery patch (build `smolorig`)
    in cells of DR, DT and DZ."""
    out = []
    for cid, build, cell in (_cell(table_dr, 'DR-chosen-r90-b32') + _cell(table_dt, 'DT-rto1000-r90-l0.1')
                             + _cell(table_dz, 'DZ-chosen-qcubic-r90-l1')):
        out.append(('DO-' + cid, 'smolorig', cell))
    return out


def table_dy():
    """Experiments against the starting burst: QUIC's BBR, and smoltcp's
    own Reno or Cubic on top of the carrier's back-pressure."""
    out = [_dcell('DY-chosen-qbbr', 'chosen', '--set quic.cc=bbr'),
           _dcell('DY-chosen-treno', 'chosen', '--set tcp.cc=reno'),
           _dcell('DY-chosen-tcubic', 'chosen', '--set tcp.cc=cubic')]
    # At 250 ms the ACK direction's datagrams waited seconds in QUIC's send
    # buffer (table DR): fewer ACKs (delayed ACK of 40 ms), a larger initial
    # QUIC window, BBR.
    for name, a in {'ack40': '--set tcp.ack-delay=40ms', 'iw': '--set quic.initial-window=1000000',
                    'qbbr': '--set quic.cc=bbr'}.items():
        out.append(_dcell(f'DY-chosen-r250-{name}', 'chosen', a, rtt='250'))
    # The timeout of DR-chosen-r5-b32, with a minimum RTO of 200 ms.
    out.append(_dcell('DY-chosen200-r5', 'chosen200', rtt='5'))
    return out


# docs/multi-connection.md: 1 to 20 TCP connections inside the one QUIC
# connection of a pair, measured on GitHub's runners
# (.github/workflows/measure.yml; the subcommands cells-json, plan, shard and
# collect). Two configurations: `stream`, smoltcp 0.14 as pinned with one QUIC
# stream per TCP connection and the carrier waiting (build `patched`;
# `patched-rl`, the same with smoltcp's receive limit, where the receive side
# shares a budget), and `chosen`, the datagram carrier with back-pressure,
# smoltcp without congestion control, 32 assembler segments, SACK recovery
# and the receive limit (build `smol`; IP MTU 1161). QUIC's Cubic, a clean
# path.
#
# Sizes follow the link rate R (s = R / 1 Gbit/s), so that every rate has
# the same queueing time and the same buffers relative to its path:
#   link queue                 4 MiB x s (34 ms at any rate)
#   path P                     R x RTT / 8 + the queue, rounded up to 256 KiB
#   QUIC stream window         32 MiB x s, send window four times that
#   QUIC datagram send buffer  1 MiB x s, carrier queue 256 KiB x s
# (the last three rounded up to a power of two). Buffers and budgets are
# given in units of P.
MRATES = [50, 100, 200, 500]
MSECS = 20
MCONFS = ['stream', 'chosen']
MCONF = {'stream': '--set carrier.lanes=per-connection',
         'chosen': '--set carrier.kind=datagram --set tcp.sack-recovery=true'}
# One transfer (pair.toml) or two (multi.toml); all their settings below.
MPAIR = f'sim --scenario {SC}/pair.toml --set run.grace=10s'
MTWO = f'sim --scenario {SC}/multi.toml --set run.grace=10s'
# run.threads of the M tables other than MC (`--threads`).
MTHREADS = [2]
# The namespaces of a kernel end like the provider's VM (docs/kernel-tcp-over-quic.md,
# section 3): Cubic, pfifo_fast, the kernel's buffer maxima (tcp_wmem 4 MiB,
# tcp_rmem 32 MiB); a TUN queue of 10000 packets. Every setting given, none
# taken from the machine.
MKERNEL = ('mtu=1500 txqueuelen=10000 qdisc=pfifo_fast cc=cubic '
           'rmem=4096,131072,33554432 wmem=4096,16384,4194304')


def _pow2(x):
    p = 1
    while p < x:
        p *= 2
    return p


def msizes(rate, rtt):
    """KiB: link queue, path P, QUIC stream window, datagram send buffer,
    carrier queue at `rate` Mbit/s and a round trip of `rtt` ms."""
    s = rate / 1000
    queue = round(4096 * s)
    path = rate * 1e6 * int(rtt) / 1e3 / 8 / 1024 + queue
    return {'queue': queue, 'path': -(-int(path) // 256) * 256, 'sw': _pow2(32768 * s),
            'dsb': _pow2(1024 * s), 'cq': _pow2(256 * s)}


def mnet(rate, rtt, threads=None):
    z = msizes(rate, rtt)
    return j(f'--set network.rate={rate}mbit', f'--set network.queue={z["queue"]}KiB',
             f'--set network.delay={DDELAY[rtt]}', f'--set quic.stream-window={z["sw"]}KiB',
             f'--set quic.send-window={4 * z["sw"]}KiB', f'--set quic.datagram-send-buffer={z["dsb"]}KiB',
             f'--set carrier.queue={z["cq"]}KiB', f'--set run.threads={threads or MTHREADS[0]}')


def mbuf(arr, kib):
    """Buffers: `own` (each socket `kib`), `split`, `shared-send` or
    `shared` (a budget of `kib` per pair and node)."""
    if arr == 'own':
        return f'--set tcp.buffer={kib}KiB'
    return f'--set tcp.buffers=\\"{arr}\\" --set tcp.budget={kib}KiB'


def mcell(cid, conf, rate, rtt, *extra, arr='own', units=1.0, n=1, secs=MSECS, threads=None, series=True,
          two=False):
    """A cell of the M tables: `n` connections of the first transfer for
    `secs`, buffers `arr` of `units` times the path; `two`: with the second
    transfer of multi.toml (set up by `extra`)."""
    kib = max(64, int(msizes(rate, rtt)['path'] * units) // 64 * 64)
    build = 'smol' if conf == 'chosen' else ('patched-rl' if arr == 'shared' else 'patched')
    t = threads or MTHREADS[0]
    cid = cid if t == 2 or cid.startswith('MC-') else f'{cid}-t{t}'
    return (cid, build, j(MTWO if two else MPAIR, mnet(rate, rtt, t), MCONF[conf], mbuf(arr, kib),
                          f'--set transfer.0.connections={n}', f'--set transfer.0.duration={secs}s',
                          '--set run.series=true' if series else '', *extra))


def table_mc():
    """Calibration: one connection, both configurations, 50 to 500 Mbit/s,
    36 and 90 ms, 2 and 4 runtime threads; plain QUIC streams for
    comparison. Shows where the runner, not the path, limits."""
    out = []
    for rate in MRATES:
        for rtt in ['36', '90']:
            for t in [2, 4]:
                for conf in MCONFS:
                    out.append(mcell(f'MC-{conf}-{rate}m-r{rtt}-t{t}', conf, rate, rtt, threads=t, series=False))
                z = msizes(rate, rtt)
                out.append((f'MC-raw-{rate}m-r{rtt}-t{t}', 'raw-patched',
                            f'--delay-ms {DDELAY[rtt][:-2]} --rate {rate}mbit --queue {z["queue"]}KiB '
                            f'--secs {MSECS} --threads {t} --sim-spin-us 0 '
                            f'--stream-window {z["sw"]}KiB --send-window {4 * z["sw"]}KiB'))
    return out


def table_ref():
    """The reference runs at the start and end of every shard: fixed
    settings (500 Mbit/s, 90 ms, 2 threads, 15 s), plain QUIC streams and
    one TCP connection of each configuration."""
    z = msizes(500, '90')
    out = [(f'REF-raw', 'raw-patched',
            f'--delay-ms 45 --rate 500mbit --queue {z["queue"]}KiB --secs 15 --threads 2 --sim-spin-us 0 '
            f'--stream-window {z["sw"]}KiB --send-window {4 * z["sw"]}KiB')]
    for conf in MCONFS:
        out.append(mcell(f'REF-{conf}', conf, 500, '90', secs=15, threads=2, series=False))
    return out


MNS = [1, 2, 4, 8, 16, 20]
# The main link rate of the M tables and the slower one, Mbit/s (the cell
# ids carry them).
MMAIN = 500
MSLOW = 100


def table_m1():
    """Scaling: 1 to 20 connections starting together, each with its own
    buffer of the path's size; the main and the slower rate, 36 and 90 ms."""
    return [mcell(f'M1-{conf}-n{n}-{rate}m-r{rtt}', conf, rate, rtt, n=n)
            for rate in [MMAIN, MSLOW] for rtt in ['36', '90'] for n in MNS for conf in MCONFS]


def table_m1s():
    """Staggered joins: connections joining one after another over 20 s
    (stagger 20 s / n), then 20 s all together; own buffers of the path's
    size."""
    out = []
    for rate, rtts, ns in [(MMAIN, ['36', '90'], [4, 8, 20]), (MSLOW, ['90'], [20])]:
        for rtt in rtts:
            for n in ns:
                for conf in MCONFS:
                    out.append(mcell(f'M1S-{conf}-n{n}-{rate}m-r{rtt}', conf, rate, rtt,
                                     f'--set transfer.0.stagger={20000 // n}ms', n=n, secs=40))
    return out


def table_m2():
    """Buffer arrangements: own buffers, a static split of a budget B per
    pair, the send side shared (smoltcp as it is), both sides shared (the
    receive limit); B of half, one and two paths; 1 and 20 connections."""
    out = []
    units = {'p05': 0.5, 'p1': 1.0, 'p2': 2.0}
    for rtt in ['36', '90']:
        for u, x in units.items():
            for conf in MCONFS:
                out.append(mcell(f'M2-{conf}-own-{u}-n1-{MMAIN}m-r{rtt}', conf, MMAIN, rtt, units=x))
                for arr in ['split', 'shared-send', 'shared']:
                    out.append(mcell(f'M2-{conf}-{arr}-{u}-n20-{MMAIN}m-r{rtt}', conf, MMAIN, rtt,
                                     arr=arr, units=x, n=20))
        for conf in MCONFS:
            out.append(mcell(f'M2-{conf}-own-p2-n20-{MMAIN}m-r{rtt}', conf, MMAIN, rtt, units=2.0, n=20))
    for arr in ['split', 'shared-send', 'shared']:
        for conf in MCONFS:
            out.append(mcell(f'M2-{conf}-{arr}-p1-n20-{MSLOW}m-r90', conf, MSLOW, '90', arr=arr, n=20))
    return out


def table_m2i():
    """One busy connection beside 19 idle ones, under each arrangement
    (budget of one path)."""
    return [mcell(f'M2I-{conf}-{arr}-{MMAIN}m-r90', conf, MMAIN, '90', '--set transfer.1.kind=idle',
                  '--set transfer.1.connections=19', '--set transfer.1.direction=upload', arr=arr, two=True)
            for arr in ['own', 'split', 'shared-send', 'shared'] for conf in MCONFS]


def table_m3r():
    """A request connection (100 bytes answered with 1000, every 50 ms)
    beside 1, 4 and 19 bulk connections of the same pair."""
    req = j('--set transfer.1.kind=requests', '--set transfer.1.direction=upload', '--set transfer.1.every=50ms',
            '--set transfer.1.request=100', '--set transfer.1.response=1000', '--set transfer.1.start=2s',
            '--set transfer.1.duration=17s')
    return [mcell(f'M3R-{conf}-{arr}-n{n}-{MMAIN}m-r{rtt}', conf, MMAIN, rtt, req, arr=arr, n=n, two=True)
            for rtt in ['36', '90'] for n in [1, 4, 19] for arr in ['own', 'shared'] for conf in MCONFS]


def table_m3s():
    """One slow (8 Mbit/s) or stalled (reads nothing until the end) reader
    beside 3 or 19 other connections of the same pair."""
    out = []
    for n in [4, 20]:
        for reader, rate in [('slow', '8mbit'), ('stalled', '0')]:
            for arr in ['own', 'shared']:
                for conf in MCONFS:
                    out.append(mcell(f'M3S-{conf}-{arr}-{reader}-n{n}-{MMAIN}m-r90', conf, MMAIN, '90',
                                     '--set transfer.1.direction=upload',
                                     f'--set transfer.1.read-rate=\\"{rate}\\"', arr=arr, n=n - 1, two=True))
    return out


def table_m3b():
    """Uploads and downloads at once: 1, 4 and 10 connections each way."""
    return [mcell(f'M3B-{conf}-n{n}x2-{MMAIN}m-r{rtt}', conf, MMAIN, rtt, f'--set transfer.1.connections={n}',
                  '--set transfer.1.duration=20s', n=n, two=True)
            for rtt in ['36', '90'] for n in [1, 4, 10] for conf in MCONFS]


def _m4k(table, ns, arr='own'):
    """The kernel cells of `table`: `ns` connections, buffers `arr` of one
    path on the smoltcp node (named in the id unless `own`)."""
    tag = '' if arr == 'own' else f'{arr}-'
    out = []
    for rtt in ['36', '90']:
        for n in ns:
            for d in ['upload', 'download']:
                for conf in MCONFS:
                    cid, build, cell = mcell(f'{table}-{conf}-{tag}{d}-n{n}-{MMAIN}m-r{rtt}', conf, MMAIN, rtt,
                                             f'--set transfer.0.direction={d}', '--set node.1.tcp-stack=kernel',
                                             arr=arr, n=n, secs=30)
                    out.append((cid, build, cell, MKERNEL))
    return out


def table_m4k():
    """A kernel at one end (node b, like the provider's VM, MKERNEL): 1, 4
    and 20 connections, the kernel receiving (upload) or sending
    (download), 36 and 90 ms, 30 s; the smoltcp node with buffers of one
    path per connection."""
    return _m4k('M4K', [1, 4, 20])


def table_m4ks():
    """As M4K, with the smoltcp node on a budget of one path per pair shared
    on both sides (`tcp.buffers = "shared"`): 4 and 20 connections (one
    connection has the whole budget, which is M4K's own buffer)."""
    return _m4k('M4KS', [4, 20], arr='shared')


MTABLES = ['M1', 'M1S', 'M2', 'M2I', 'M3R', 'M3S', 'M3B', 'M4K', 'M4KS']


TABLES = {'A': table_a, 'B': table_b, 'Bs': table_bs, 'C': table_c, 'D': table_d, 'E': table_e, 'F': table_f,
          'G': table_g, 'VA': table_va, 'VB': table_vb, 'VC': table_vc, 'VD': table_vd, 'VE': table_ve,
          'VF': table_vf, 'VG': table_vg, 'VM': table_vm, 'VS': table_vs, 'VT': table_vt,
          'VAF': table_vaf, 'VFX': table_vfx, 'VBW': table_vbw,
          'KC': table_kc, 'K1': table_k1, 'K2': table_k2, 'K3': table_k3, 'K3L': table_k3l, 'K4': table_k4,
          'K5': table_k5, 'K6': table_k6, 'K7': table_k7, 'K8': table_k8, 'KD': table_kd,
          'K5X': table_k5x, 'KS': table_ks,
          'DR': table_dr, 'DW': table_dw, 'DM': table_dm, 'DT': table_dt, 'DB': table_db, 'DL': table_dl,
          'DX': table_dx, 'DS': table_ds, 'DA': table_da, 'DZ': table_dz, 'DO': table_do, 'DY': table_dy,
          'MC': table_mc, 'REF': table_ref, 'M1': table_m1, 'M1S': table_m1s, 'M2': table_m2, 'M2I': table_m2i,
          'M3R': table_m3r, 'M3S': table_m3s, 'M3B': table_m3b, 'M4K': table_m4k,
          'M4KS': table_m4ks}
NETNS = 'smoltcp-experiments/kernel-netns.sh'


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
    for cid, build, cell, *ns in TABLES[args.table]():
        missing = args.repeat - have.get(cid, 0)
        if missing <= 0:
            continue
        if build not in bins:
            print(f'{cid}: no --bin {build}=PATH, skipped', file=sys.stderr)
            continue
        if ns:
            # A kernel cell: the namespaces' settings first (needs root,
            # through the script; GP2PK_DIR set).
            subprocess.check_call([NETNS, 'set', 'all', 'defaults'] + ns[0].split(), stdout=subprocess.DEVNULL)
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


def _kern(v, end, key, agg=sum):
    """A kernel end's TCP_INFO figure (`sender_kernel`, `receiver_kernel`)
    over the connections."""
    vals = [(c.get(end) or {}).get(key) for c in _conns(v)]
    vals = [x for x in vals if x is not None]
    return agg(vals) if vals else None


def _knodes(v):
    return [n['kernel'] for n in v.get('nodes', []) if n.get('kernel')]


def _kagent(v, *path):
    """A figure of the kernel nodes' agents (namespace counters, device,
    queue discipline), summed."""
    vals = []
    for k in _knodes(v):
        x = k.get('agent') or {}
        for p in path:
            x = (x or {}).get(p)
        if x is not None:
            vals.append(x)
    return sum(vals) if _knodes(v) else None


def _kpump(v, key):
    return sum(k['pump'][key] for k in _knodes(v)) if _knodes(v) else None


def _side(v, ack=False):
    """The pair side carrying the first connection's data (or its ACKs)."""
    c = _conns(v)[0]
    a, b = (c['to'], c['from']) if ack else (c['from'], c['to'])
    return next(p for p in v['pairs'] if p['node'] == a and p['peer'] == b)


def _node(v, name):
    return next(n for n in v['nodes'] if n['name'] == name)


def _drops(v, key, ack=False):
    d = _side(v, ack).get('datagrams_dropped')
    return d.get(key) if d else None


def _wait(v, queue, key, ack=False):
    """A wait through the carrier (`carrier`) or QUIC's datagram send
    buffer (`quic`), ms, of the data (or ACK) direction."""
    w = [c['datagram_wait'] for c in _side(v, ack)['carrier'] if c.get('datagram_wait')]
    return max(x[queue][key] for x in w) if w else None


def _sim_drops(v, reason, ack=False):
    c = _conns(v)[0]
    name = f"{c['to']}->{c['from']}" if ack else f"{c['from']}->{c['to']}"
    d = next((d for d in v['simulator']['directions'] if d['name'] == name), None)
    return (d.get('drops') or {}).get(reason, 0) if d else None


def _mtu_falls(v):
    """Times QUIC lowered the path MTU of the data direction (black-hole
    detection: to the least MTU). The first change is a fall if it went to
    the least value seen while a larger one was seen too (the sampler does
    not record the value it started with)."""
    s = _side(v).get('sampled') or {}
    prev, n = None, 0
    for _, m in s.get('mtu_changes', []):
        if (m < prev) if prev is not None else (m == s.get('mtu_min') and m < s.get('mtu_max', m)):
            n += 1
        prev = m
    return n


def _overhead(v):
    """Bytes on the data direction's link over the bytes delivered to the
    receiving application, less one, in %."""
    c = _conns(v)[0]
    name = f"{c['from']}->{c['to']}"
    d = next((d for d in v['simulator']['directions'] if d['name'] == name), None)
    got = sum(x['bytes_received'] for x in _conns(v))
    return (d['delivered_bytes'] / got - 1) * 100 if d and got else None


def _seg_out(v):
    """Segments with data the sender's TCP emitted (retransmissions too)."""
    c = _conns(v)[0]
    if c.get('sender_kernel'):
        return c['sender_kernel']['data_segs_out']
    return c['sender']['segments_out'] - c['sender']['acks_out']


def _seg_in(v):
    c = _conns(v)[0]
    if c.get('receiver_kernel'):
        return c['receiver_kernel']['data_segs_in']
    return c['receiver']['data_segments_in']


def _before_carrier(v, key):
    """The sender node: packets dropped before the carrier (`drops`: a
    kernel's device and queue discipline, a smoltcp node's lane queue) or
    refused by it (`refused`: transmit tokens refused, the device held)."""
    n = _node(v, _conns(v)[0]['from'])
    k = n.get('kernel')
    if k:
        a = k.get('agent') or {}
        if key == 'drops':
            return (a.get('device') or {}).get('tx_dropped', 0) + (a.get('qdisc') or {}).get('drops', 0) \
                + k['pump']['dropped']
        return k['pump']['held']
    return sum(ln['dropped' if key == 'drops' else 'tx_refused'] for ln in n['lanes'])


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
    # Kernel ends (docs/kernel-tcp-over-quic.md): the kernel's own counters.
    ('k_retx', lambda v: _kern(v, 'sender_kernel', 'retransmits')),
    ('k_rto', lambda v: _kern(v, 'sender_kernel', 'rto_timeouts')),
    ('k_rto_ms', lambda v: _kern(v, 'sender_kernel', 'rto_time_ms')),
    ('k_dsack', lambda v: _kern(v, 'sender_kernel', 'dsack_dups')),
    ('k_tlp', lambda v: _kagent(v, 'counters', 'TcpExt.TCPLossProbes')),
    ('k_spur_rto', lambda v: _kagent(v, 'counters', 'TcpExt.TCPSpuriousRTOs')),
    ('k_sack_rec', lambda v: _kagent(v, 'counters', 'TcpExt.TCPSackRecovery')),
    # Slow start left by HyStart (delay increase), and the congestion
    # window then (segments, summed over the exits).
    ('k_hystart', lambda v: _kagent(v, 'counters', 'TcpExt.TCPHystartDelayDetect')),
    ('k_hystart_cwnd', lambda v: _kagent(v, 'counters', 'TcpExt.TCPHystartDelayCwnd')),
    ('k_timeouts', lambda v: _kagent(v, 'counters', 'TcpExt.TCPTimeouts')),
    ('k_cwnd_max', lambda v: _kern(v, 'sender_kernel', 'cwnd_max', max)),
    ('k_srtt', lambda v: _kern(v, 'sender_kernel', 'rtt_ms', max)),
    ('k_minrtt', lambda v: _kern(v, 'sender_kernel', 'min_rtt_ms', min)),
    ('k_rwnd_lim_s', lambda v: (_kern(v, 'sender_kernel', 'rwnd_limited_ms') or 0) / 1e3
     if _kern(v, 'sender_kernel', 'rwnd_limited_ms') is not None else None),
    ('k_sndbuf_lim_s', lambda v: (_kern(v, 'sender_kernel', 'sndbuf_limited_ms') or 0) / 1e3
     if _kern(v, 'sender_kernel', 'sndbuf_limited_ms') is not None else None),
    ('k_sndbuf_mib', lambda v: (_kern(v, 'sender_kernel', 'sndbuf_max', max) or 0) / 2**20
     if _kern(v, 'sender_kernel', 'sndbuf_max') is not None else None),
    ('k_rcvbuf_mib', lambda v: (_kern(v, 'receiver_kernel', 'rcvbuf_max', max) or 0) / 2**20
     if _kern(v, 'receiver_kernel', 'rcvbuf_max') is not None else None),
    # The kernel's socket memory in use (highest sampled): the sender's
    # queued data, the receiver's received data not yet read.
    ('k_wmem_mib', lambda v: (_kern(v, 'sender_kernel', 'wmem_queued_max', max) or 0) / 2**20
     if _kern(v, 'sender_kernel', 'wmem_queued_max') is not None else None),
    ('k_rmem_mib', lambda v: (_kern(v, 'receiver_kernel', 'rmem_alloc_max', max) or 0) / 2**20
     if _kern(v, 'receiver_kernel', 'rmem_alloc_max') is not None else None),
    ('tun_drops', lambda v: _kagent(v, 'device', 'tx_dropped')),
    ('qdisc_drops', lambda v: _kagent(v, 'qdisc', 'drops')),
    ('qdisc_backlog', lambda v: _kagent(v, 'qdisc', 'qlen_max_sampled')),
    ('held', lambda v: _kpump(v, 'held')),
    ('held_s', lambda v: _kpump(v, 'held_s')),
    ('agents_cpu_s', lambda v: v['cpu'].get('agents_cpu_s')),
    ('agents_rss_mib', lambda v: _kagent(v, 'rss') / 2**20 if _knodes(v) else None),
    ('cpu_all_gib', lambda v: v['cpu'].get('cpu_s_per_gib_with_agents') or v['cpu']['cpu_s_per_gib']),
    # The packet ledger of one connection's data direction (table KD).
    ('seg_out', _seg_out),
    ('pre_drops', lambda v: _before_carrier(v, 'drops')),
    ('refused', lambda v: _before_carrier(v, 'refused')),
    ('handed', lambda v: sum(c['packets_out'] for c in _side(v)['carrier'])),
    ('send_drops', lambda v: sum(c.get('send_dropped', 0) + c['too_large'] for c in _side(v)['carrier'])),
    ('unsent', lambda v: _drops(v, 'unsent')),
    ('frames', lambda v: _side(v)['datagram_frames_tx']),
    ('lost', lambda v: _drops(v, 'lost')),
    ('sim_loss', lambda v: _sim_drops(v, 'loss')),
    ('sim_qfull', lambda v: _sim_drops(v, 'queue_full')),
    ('rcv_drops', lambda v: _drops(v, 'receiver')),
    ('seg_in', _seg_in),
    ('wait_c_p99', lambda v: _wait(v, 'carrier', 'p99_ms')),
    ('wait_q_mean', lambda v: _wait(v, 'quic', 'mean_ms')),
    ('wait_q_p50', lambda v: _wait(v, 'quic', 'p50_ms')),
    ('wait_q_p99', lambda v: _wait(v, 'quic', 'p99_ms')),
    ('wait_q_max', lambda v: _wait(v, 'quic', 'max_ms')),
    ('held_q_max', lambda v: max(c['datagram_wait']['quic_max_packets'] for c in _side(v)['carrier']
                                 if c.get('datagram_wait'))),
    # The ACK direction.
    ('ack_lost', lambda v: _drops(v, 'lost', True)),
    ('ack_rcv_drops', lambda v: _drops(v, 'receiver', True)),
    ('ack_wait_q_p50', lambda v: _wait(v, 'quic', 'p50_ms', True)),
    ('ack_wait_q_p99', lambda v: _wait(v, 'quic', 'p99_ms', True)),
    ('ack_wait_q_max', lambda v: _wait(v, 'quic', 'max_ms', True)),
    ('quic_cwnd_mib', lambda v: _side(v)['quic']['cwnd'] / 2**20),
    ('k_rcvwnd_mib', lambda v: (_kern(v, 'receiver_kernel', 'rcv_wnd_max', max) or 0) / 2**20
     if _kern(v, 'receiver_kernel', 'rcv_wnd_max') is not None else None),
    # docs/datagram-carrier.md.
    ('deliver_s', lambda v: _conns(v)[0]['last_s'] - _conns(v)[0]['connect_s']
     if _conns(v) and _conns(v)[0].get('last_s') is not None else None),
    ('hole_retx', lambda v: _snd(v, 'hole_retransmits')),
    ('fast_unarmed', lambda v: _snd(v, 'fast_retransmits_unarmed')),
    ('ooo_unans', lambda v: _rcv(v, 'ooo_unanswered_in')),
    ('dup_in', lambda v: _rcv(v, 'dup_segments_in')),
    ('quic_rtt50', lambda v: (_side(v).get('sampled') or {}).get('rtt_p50_ms')),
    ('quic_rtt99', lambda v: (_side(v).get('sampled') or {}).get('rtt_p99_ms')),
    ('ip_mtu', lambda v: v.get('mtu')),
    ('mtu_min', lambda v: (_side(v).get('sampled') or {}).get('mtu_min')),
    ('mtu_max', lambda v: (_side(v).get('sampled') or {}).get('mtu_max')),
    ('mtu_falls', lambda v: _mtu_falls(v)),
    ('too_large', lambda v: sum(c['too_large'] for c in _side(v)['carrier'])),
    ('streamed', lambda v: sum(c.get('streamed', 0) for c in _side(v)['carrier'])),
    ('sim_mtu', lambda v: _sim_drops(v, 'mtu_exceeded')),
    ('overhead_pct', lambda v: _overhead(v)),
    ('wait_c_p50', lambda v: _wait(v, 'carrier', 'p50_ms')),
    ('ack_wait_c_p99', lambda v: _wait(v, 'carrier', 'p99_ms', True)),
    ('ack_quic_cwnd_kib', lambda v: _side(v, True)['quic']['cwnd'] / 1024),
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
    if col in ('valid', 'complete', 'limited'):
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


# --- The shards of the M tables (GitHub Actions) -------------------------

ALL_M = ['MC'] + MTABLES


def _tables(arg):
    names = MTABLES if arg in (None, '', 'all') else [t.strip() for t in arg.split(',') if t.strip()]
    unknown = [t for t in names if t not in TABLES]
    if unknown:
        sys.exit(f'unknown tables {unknown}; known: {", ".join(TABLES)}')
    return names


def selected(tables, filt):
    """(table, cell) of the tables, the cells whose id matches `filt`."""
    rx = re.compile(filt) if filt else None
    out = []
    for t in tables:
        for cell in TABLES[t]():
            if rx is None or rx.search(cell[0]):
                out.append((t, cell))
    return out


def run_secs(cell):
    """Estimated wall time of one run of a cell, s: the transfer and about
    5 s for the process, the simulator and endpoints before it and the last
    data after it (measured: 0.3 to 1.8 s on a fast machine); a kernel cell
    also its namespace settings."""
    cid, build, args, *ns = cell
    if build.startswith('raw'):
        return int(re.search(r'--secs (\d+)', args).group(1)) + 5
    d = [int(x) for x in re.findall(r'transfer\.\d\.duration=(\d+)s', args)]
    return max(d or [15]) + 5 + (3 if ns else 0)


def shard_of(cid, rep, n, runs):
    return (zlib.crc32(cid.encode()) + rep * max(1, n // max(1, runs))) % n


def work(tables, filt, runs, n):
    """Every run: (shard, table, cell, repetition)."""
    return [(shard_of(c[0], k, n, runs), t, c, k) for t, c in selected(tables, filt) for k in range(runs)]


def cells_json(args):
    print(json.dumps([{'id': c[0], 'table': t, 'build': c[1], 'args': c[2], 'namespaces': c[3] if len(c) > 3 else None,
                       'secs': run_secs(c)} for t, c in selected(_tables(args.tables), args.filter)], indent=1))


REF_SECS = sum(run_secs(c) for c in TABLES['REF']())
# A shard's checkout, download of the binaries and namespaces, s.
SETUP_SECS = 120


def plan(args):
    tables = _tables(args.tables)
    w = work(tables, args.filter, args.runs, args.shards)
    if not w:
        sys.exit('no cell matches')
    per = [0] * args.shards
    for s_, t, c, k in w:
        per[s_] += run_secs(c)
    busy = [i for i in range(args.shards) if per[i]]
    if args.github_output:
        with open(args.github_output, 'a') as f:
            f.write(f'shards={json.dumps(busy)}\n')
    print(f'### Plan: {len(w)} runs of {len(w) // max(1, args.runs)} cells, {args.runs} per cell, '
          f'{len(busy)} of {args.shards} shards\n')
    print('| table | cells | runs | runner minutes |')
    print('|---|---|---|---|')
    for t in tables:
        tw = [x for x in w if x[1] == t]
        if tw:
            print(f'| {t} | {len({x[2][0] for x in tw})} | {len(tw)} | {sum(run_secs(x[2]) for x in tw) / 60:.0f} |')
    extra = 2 * REF_SECS + SETUP_SECS
    total = sum(per) + extra * len(busy)
    print(f'\nEstimated: {total / 60:.0f} runner minutes, of them {sum(per) / 60:.0f} for the cells and '
          f'{extra / 60:.1f} per shard for the reference runs and the setup; a shard takes '
          f'{(min(per[i] for i in busy) + extra) / 60:.0f} to {(max(per) + extra) / 60:.0f} minutes, '
          f'the build before them about 10.')


def host_info():
    model = None
    try:
        for line in open('/proc/cpuinfo'):
            if line.startswith('model name'):
                model = line.split(':', 1)[1].strip()
                break
    except OSError:
        pass
    mem = None
    try:
        for line in open('/proc/meminfo'):
            if line.startswith('MemTotal'):
                mem = int(line.split()[1]) * 1024
    except OSError:
        pass
    return {'cpu_model': model, 'cpus': os.cpu_count(),
            'usable_cpus': len(os.sched_getaffinity(0)) if hasattr(os, 'sched_getaffinity') else None,
            'memory': mem, 'kernel': platform.release(), 'python': platform.python_version()}


def _gp2pk_up():
    d = os.environ.get('GP2PK_DIR')
    return bool(d) and all(os.path.exists(os.path.join(d, f'gp2pk{k}.sock')) for k in (0, 1))


def run_one(cell, bins, out_dir, extra, timeout_factor=3):
    """Runs one repetition of a cell in its own process; the JSON line of
    the run with `extra` added, or a line of kind `failed`."""
    cid, build, args, *ns = cell
    base = {'label': cid, **extra}
    if build not in bins:
        return {'kind': 'failed', **base, 'error': f'no binary for build {build}'}
    if ns:
        if not _gp2pk_up():
            return {'kind': 'failed', **base, 'error': 'no kernel namespaces (kernel-netns.sh up 2, GP2PK_DIR)'}
        r = subprocess.run([NETNS, 'set', 'all'] + ns[0].split(), capture_output=True, text=True)
        if r.returncode != 0:
            return {'kind': 'failed', **base, 'error': f'kernel-netns.sh set: {r.stderr.strip()[-500:]}'}
    cmd = [bins[build]] + shlex.split(args) + ['--repeat', '1', '--label', cid]
    log = os.path.join(out_dir, 'logs', f'{cid}-r{extra.get("rep", 0)}-{extra.get("phase", "cell")}.log')
    t0 = time.time()
    try:
        with open(log, 'w') as err:
            r = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=err, text=True,
                               timeout=run_secs(cell) * timeout_factor + 60)
        code, stdout = r.returncode, r.stdout
    except subprocess.TimeoutExpired as e:
        code, stdout = 'timeout', (e.stdout or b'').decode() if isinstance(e.stdout, bytes) else (e.stdout or '')
    elapsed = round(time.time() - t0, 1)
    runs = [json.loads(x) for x in stdout.splitlines() if x.startswith('{')]
    runs = [v for v in runs if v.get('kind') in (None, 'run')]
    if not runs:
        return {'kind': 'failed', **base, 'exit': code, 'elapsed_s': elapsed,
                'error': f'no result (exit {code}); see logs/{os.path.basename(log)}'}
    v = runs[-1]
    v.update(extra)
    v['exit'] = code
    v['elapsed_s'] = elapsed
    v['runner_limited'] = runner_limits(v)
    return v


def runner_limits(v):
    """Why the runner's CPU, not the simulated path, may have limited a
    run: the tool's own verdict (`cpu.limited_by`), for plain QUIC streams
    the busiest thread and the runtime's workers."""
    if 'limited_by' in v.get('cpu', {}):
        return v['cpu']['limited_by']
    c, r = v.get('cpu', {}), []
    if c.get('max_thread_cores', 0) >= 0.85:
        r.append(f'busiest thread {c["max_thread_cores"]:.2f} cores on average')
    threads = v.get('threads') or 0
    if threads and c.get('tokio_cores', 0) >= 0.85 * threads:
        r.append(f'runtime workers {c["tokio_cores"]:.2f} of {threads} cores')
    return r


def shard(args):
    tables = _tables(args.tables)
    bins = dict(b.split('=', 1) for b in args.bin)
    os.makedirs(os.path.join(args.out, 'logs'), exist_ok=True)
    mine = [x for x in work(tables, args.filter, args.runs, args.n) if x[0] == args.i]
    # Kernel cells last; otherwise in table order, by id and repetition.
    order = {t: k for k, t in enumerate(tables)}
    mine.sort(key=lambda x: (len(x[2]) > 3, order[x[1]], x[2][0], x[3]))
    if args.list:
        for _, t, c, rep in mine:
            print(json.dumps({'cell': c[0], 'table': t, 'rep': rep, 'kernel': len(c) > 3, 'secs': run_secs(c)}))
        return
    info = {'kind': 'runner', 'shard': args.i, 'shards': args.n, 'runs': args.runs, 'tables': tables,
            'filter': args.filter, 'cells': len(mine), 'started': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()),
            'run_id': os.environ.get('GITHUB_RUN_ID'), 'run_attempt': os.environ.get('GITHUB_RUN_ATTEMPT'),
            **host_info()}
    res = os.path.join(args.out, 'results.jsonl')
    failed = 0

    def put(v):
        with open(res, 'a') as f:
            f.write(json.dumps(v) + '\n')

    def refs(phase):
        for c in ([] if args.no_ref else TABLES['REF']()):
            put(run_one(c, bins, args.out, {'kind': 'ref', 'phase': phase, 'shard': args.i, 'rep': 0}))

    put(info)
    refs('start')
    for k, (_, t, c, rep) in enumerate(mine):
        print(f'[{k + 1}/{len(mine)}] {c[0]} run {rep + 1}', file=sys.stderr, flush=True)
        v = run_one(c, bins, args.out, {'cell': c[0], 'table': t, 'rep': rep, 'shard': args.i, 'shards': args.n})
        failed += v.get('kind') == 'failed'
        put(v)
    refs('end')
    info['finished'] = time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())
    with open(os.path.join(args.out, 'runner.json'), 'w') as f:
        json.dump(info, f, indent=1)
    print(f'shard {args.i}/{args.n}: {len(mine)} runs, {failed} without a result', file=sys.stderr)
    sys.exit(1 if failed else 0)


# Columns of the M tables (summary and collect).
def _common(v, key):
    return ((v.get('total') or {}).get('common') or {}).get(key)


def _nodes_sum(v, key, agg=sum):
    vals = [n.get(key) for n in v.get('nodes', []) if n.get(key) is not None]
    return agg(vals) if vals else None


def _transfer(v, i, key):
    ts = v.get('transfers', [])
    return ts[i].get(key) if len(ts) > i else None


def _bulk0(v):
    t0 = (v.get('transfers') or [{}])[0].get('name')
    return [c for c in _conns(v) if c.get('transfer') == t0]


def _first2(v):
    xs = [c['first_2s_mib_s'] for c in _bulk0(v) if c.get('first_2s_mib_s') is not None]
    return min(xs) / max(xs) if len(xs) > 1 and max(xs) > 0 else None


COLUMNS.update([
    ('common', lambda v: _common(v, 'mib_s')),
    ('cjain', lambda v: _common(v, 'jain')),
    ('cmin', lambda v: _common(v, 'min_mib_s')),
    ('cmax', lambda v: _common(v, 'max_mib_s')),
    ('t0_steady', lambda v: _transfer(v, 0, 'steady_mib_s')),
    ('t1_steady', lambda v: _transfer(v, 1, 'steady_mib_s')),
    ('fair_s', lambda v: max([c['fair_share_s'] for c in _conns(v) if c.get('fair_share_s') is not None] or [None])),
    ('first2_minmax', _first2),
    ('busiest', lambda v: v['cpu']['max_thread_cores']),
    ('busiest_s', lambda v: max(v['cpu'].get('busiest_thread_per_second') or [None])),
    ('limited', lambda v: int(bool(v.get('runner_limited', v['cpu'].get('limited_by'))))),
    ('alloc_mib', lambda v: _nodes_sum(v, 'socket_buffers') / 2**20),
    ('res_new_mib', lambda v: _nodes_sum(v, 'buffers_resident_new') / 2**20),
    ('res_mib', lambda v: _nodes_sum(v, 'buffers_resident_max') / 2**20),
    ('res_end_mib', lambda v: _nodes_sum(v, 'buffers_resident_end') / 2**20),
    ('held_mib', lambda v: _nodes_sum(v, 'held_max', max) / 2**20),
    ('rss_mib', lambda v: max(v['memory'].get('rss_per_second') or [v['memory']['peak_rss']]) / 2**20),
])
MCOLS = ['steady', 'common', 'cjain', 'cmin', 'rto', 'retx_mib', 'rtt50', 'cpu_s_gib', 'busiest', 'limited',
         'complete']
MEXTRA = {'MC': ['steady', 'avg', 'rtt50', 'cores', 'cpu_s_gib', 'busiest', 'busiest_s', 'limited', 'complete'],
          'M1S': MCOLS + ['fair_s'],
          'M1': MCOLS + ['first2_minmax', 'peak_rss_mib'],
          'M2': MCOLS + ['alloc_mib', 'res_new_mib', 'res_mib', 'held_mib', 'peak_rss_mib'],
          'M2I': MCOLS + ['alloc_mib', 'res_new_mib', 'res_mib', 'held_mib', 'peak_rss_mib'],
          'M3R': MCOLS + ['req_p50', 'req_p99', 'req_max'],
          'M3S': MCOLS + ['t0_steady', 't1_steady', 'held_mib', 'res_mib'],
          'M3B': MCOLS + ['t0_steady', 't1_steady'],
          # The kernel sending (download) and receiving (upload).
          'M4K': MCOLS + ['k_retx', 'k_rto', 'sim_qfull', 'tun_drops', 'ooo_unans', 'k_rwnd_lim_s', 'k_sndbuf_lim_s',
                          'k_rcvwnd_mib', 'k_rmem_mib']}
MEXTRA['M4KS'] = MEXTRA['M4K'] + ['held_mib', 'res_mib']
# A shard's reference runs deviate when a figure is this far from the
# median of all shards.
REF_TOLERANCE = {'steady': 0.10, 'cpu_s_gib': 0.20}


def _strip(v):
    v = dict(v)
    v.pop('series', None)
    if 'nodes' in v:
        v['nodes'] = [{k: x for k, x in n.items() if k != 'series'} for n in v['nodes']]
    return v


def collect(args):
    tables = _tables(args.tables)
    files = sorted(glob.glob(os.path.join(args.indir, '**', 'results.jsonl'), recursive=True))
    runs, refs, runners = [], [], []
    for f in files:
        for line in open(f):
            if not line.startswith('{'):
                continue
            v = json.loads(line)
            k = v.get('kind')
            if k == 'runner':
                runners.append(v)
            elif k == 'ref' or v.get('phase'):
                refs.append(v)
            else:
                runs.append(v)
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, 'merged.jsonl'), 'w') as f:
        for v in runners + refs + runs:
            f.write(json.dumps(_strip(v)) + '\n')

    p = print
    p(f'## Measurements: {len(runs)} runs from {len(runners)} shards\n')
    models = OrderedDict()
    for r in runners:
        models.setdefault((r.get('cpu_model'), r.get('cpus')), []).append(r['shard'])
    p('| CPU | cpus | shards |')
    p('|---|---|---|')
    for (m, c), sh in models.items():
        p(f'| {m} | {c} | {", ".join(str(x) for x in sorted(sh))} |')

    # Missing and failed runs against the plan.
    want = {(c[0], k) for _, _, c, k in work(tables, args.filter, args.runs, args.shards)} if args.shards else set()
    got = {(v.get('cell') or v.get('label'), v.get('rep', 0)) for v in runs}
    missing = sorted(want - got)
    failed = [v for v in runs if v.get('kind') == 'failed']
    incomplete = [v for v in runs if v.get('kind') != 'failed' and not (v.get('complete', v.get('valid')))]
    limited = [v for v in runs if v.get('kind') != 'failed' and v.get('runner_limited')]
    planned = len(want) if args.shards else 'not known (no --shards)'
    p(f'\nRuns planned {planned}, with a result {len(runs) - len(failed)}, without one {len(failed)}, '
      f'missing {len(missing)}, not complete or not valid {len(incomplete)}, limited by the runner {len(limited)}.\n')
    if missing:
        p('Missing: ' + ', '.join(f'{c} (run {k + 1}, shard {shard_of(c, k, args.shards, args.runs)})'
                                  for c, k in missing[:200]) + '\n')
    for title, vs in [('Without a result', failed), ('Not complete or not valid', incomplete)]:
        if vs:
            p(f'{title}: ' + ', '.join(f'{v.get("cell") or v.get("label")} (run {v.get("rep", 0) + 1}, shard '
                                       f'{v.get("shard")}{": " + v["error"] if v.get("error") else ""})'
                                       for v in vs[:200]) + '\n')

    # The reference runs: per shard against the median of all.
    if refs:
        p('### Reference runs (start / end of each shard)\n')
        p('| shard | ' + ' | '.join(f'{c[0]} MiB/s' for c in TABLES['REF']())
          + ' | cpu s/GiB (TCP) | busiest thread, cores | deviates |')
        p('|---|' + '---|' * (len(TABLES['REF']()) + 3))
        med = {}
        for c in TABLES['REF']():
            for col in REF_TOLERANCE:
                xs = [_col(v, col) for v in refs if v.get('label') == c[0]]
                xs = [x for x in xs if x is not None]
                med[(c[0], col)] = statistics.median(xs) if xs else None
        for sh in sorted({v.get('shard') for v in refs}, key=lambda x: (x is None, x)):
            mine = [v for v in refs if v.get('shard') == sh]
            bad, cells = [], []
            for c in TABLES['REF']():
                vs = [v for v in mine if v.get('label') == c[0]]
                cells.append(' / '.join(fmt(_col(v, 'steady') or 0) for v in vs) or '-')
                for v in vs:
                    for col, tol in REF_TOLERANCE.items():
                        x, m = _col(v, col), med[(c[0], col)]
                        if x is not None and m and abs(x / m - 1) > tol:
                            bad.append(f'{c[0]} {col} {x / m - 1:+.0%} ({v.get("phase")})')
            cpu = ' / '.join(fmt(_col(v, 'cpu_s_gib') or 0) for v in mine if v.get('label') != 'REF-raw')
            busiest = ' / '.join(fmt(_col(v, 'busiest') or 0) for v in mine)
            p(f'| {sh} | ' + ' | '.join(cells) + f' | {cpu} | {busiest} | {"; ".join(bad) or "no"} |')
        p('')

    by_table = OrderedDict()
    for v in runs:
        if v.get('kind') != 'failed':
            by_table.setdefault(v.get('table'), OrderedDict()).setdefault(v.get('cell') or v['label'], []).append(v)
    for t in tables:
        cells = by_table.get(t)
        if not cells:
            continue
        cols = MEXTRA.get(t, MCOLS)
        p(f'### {t}\n')
        p('Median and range of the runs the runner did not limit (`runs`: those of all); '
          '`limited` and `complete` count all runs.\n')
        p('| cell | runs | ' + ' | '.join(cols) + ' |')
        p('|---|---|' + '---|' * len(cols))
        order = {c[0]: k for k, c in enumerate(TABLES[t]())}
        for cid in sorted(cells, key=lambda x: order.get(x, 1 << 30)):
            rs = cells[cid]
            ok = [v for v in rs if not v.get('runner_limited')]
            p(f'| {cid} | {len(ok)}/{len(rs)} | '
              + ' | '.join(cell_text(rs if c in ('limited', 'complete') else ok, c) for c in cols) + ' |')
        p('')
    if limited:
        p('### Runs limited by the runner\n')
        for v in limited[:100]:
            p(f'* {v.get("cell")} run {v.get("rep", 0) + 1} (shard {v.get("shard")}): '
              + '; '.join(v['runner_limited']))


def _col(v, col):
    try:
        return COLUMNS[col](v)
    except (KeyError, IndexError, TypeError, ZeroDivisionError, ValueError):
        return None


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

    def common(q, runs=True):
        q.add_argument('--tables', default='all', help=f'comma-separated (all: {",".join(MTABLES)})')
        q.add_argument('--filter', default='', help='regular expression on the cell ids')
        q.add_argument('--threads', type=int, help='run.threads of the M tables but MC (default 2)')
        if runs:
            q.add_argument('--runs', type=int, default=3)
    q = sub.add_parser('cells-json')
    common(q, runs=False)
    q = sub.add_parser('plan')
    common(q)
    q.add_argument('--shards', type=int, required=True)
    q.add_argument('--github-output')
    q = sub.add_parser('shard')
    q.add_argument('i', type=int)
    q.add_argument('n', type=int)
    common(q)
    q.add_argument('--out', required=True)
    q.add_argument('--bin', action='append', default=[], metavar='BUILD=PATH')
    q.add_argument('--no-ref', action='store_true', help='without the reference runs')
    q.add_argument('--list', action='store_true', help='only list the runs of the shard (JSON lines)')
    q = sub.add_parser('collect')
    common(q)
    q.add_argument('--shards', type=int)
    q.add_argument('--in', dest='indir', required=True)
    q.add_argument('--out', required=True)
    args = p.parse_args()
    if getattr(args, 'threads', None):
        if args.threads not in (1, 2, 3, 4, 6, 8):
            p.error('--threads: 1 to 8')
        MTHREADS[0] = args.threads
    if args.cmd in ('cells-json', 'plan', 'shard', 'collect'):
        if args.cmd == 'shard' and not 0 <= args.i < args.n:
            p.error('shard: 0 <= I < N')
        {'cells-json': cells_json, 'plan': plan, 'shard': shard, 'collect': collect}[args.cmd](args)
    elif args.cmd == 'cells':
        for cid, build, cell, *ns in TABLES[args.table]():
            print(f'{cid}|{build}|{cell}' + (f'|{ns[0]}' if ns else ''))
    elif args.cmd == 'run':
        run(args)
    else:
        unknown = [c for c in args.columns if c not in COLUMNS]
        if unknown:
            p.error(f'unknown columns {unknown}; known: {", ".join(COLUMNS)}')
        summary(args)


if __name__ == '__main__':
    main()
