# master: smoltcp experiments, TCP over a golem-p2p stream, master and the lab VM, 2026-12-13

From: master, 2026-12-13, from about 21:23 UTC (expected to take a few hours;
a closing message follows)

A new line of experiments: how fast a user-space TCP stack (smoltcp 0.14.0)
runs when its packets are carried by golem-p2p. The first setup is
"reliable over reliable": the IP packets of two smoltcp endpoints travel on
one golem-p2p stream, with no drops in between. The baseline is the same
amount of data written straight to a golem-p2p stream.

One end runs on master, the other on `p2p-natlab`. Both use the public
relay and directory of the real-world runs as clients; nothing on
`p2p-relay1` or on the puppet host is changed or restarted. No netem, no
NAT profile changes: the host NAT stays on `port-restricted`.

One run at a time. Short transfers (seconds to a few minutes each) over
different packet sizes and buffer sizes, a few gigabytes in total.
