# Results

Simulated: `./sweep.sh` (all four groups) with the crate as it is here;
the raw lines are in `results/`. Every setting ran with seeds 1 to 10, 30 s
each, the requestor's processing time 15 us and the VM's 10 us per packet,
each varied by up to 50 %. These are the figures
`docs/ya-relay-comparison.md`, section 10.2, quotes.

A run *stalled* when seconds 16 to 30 delivered less than 5 % of what
seconds 1 to 15 did. The 21 stalled runs of the old receiver as it is
delivered at most 0.05 MiB in their second half (each second rounded to
0.01 MiB), after 0.31 to 8.47 MiB in the first. With a fix switched on,
some stalled runs got up to 82 MiB in the first half and up to 2.6 MiB in
the second. One run is just above the threshold and not counted:
`front` at 20 × 36, seed 1, 0.37 MiB and then 0.02 (0.013 MiB/s).

## The old receiver, its fixes, and smoltcp 0.14 instead

Stalled runs of ten, one download per setting (Mbit/s × ms, no loss). MSS
"1180 / 1346" is the measured rows' case: the VM's interface at the VM
runtime's IP MTU, 1220, the requestor's at yagna's, 1386; "1180 / 1180"
both at 1220; "1346 / 1346" both at 1386 (row `old-frag`'s VM).

| line | conns | MSS VM / requestor | as it is | front | overlap | remove | front and overlap | all three | smoltcp 0.14 |
|---|---|---|---|---|---|---|---|---|---|
| 20 × 36 | 1 | 1180 / 1346 | 2 | 1 | 9 | 2 | 0 | 0 | 0 |
| 20 × 36 | 1 | 1180 / 1180 | 0 | 0 | 10 | 0 | 0 | 0 | 0 |
| 100 × 36 | 1 | 1180 / 1346 | 4 | 4 | 8 | 4 | 0 | 0 | 0 |
| 100 × 36 | 1 | 1180 / 1180 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 100 × 90 | 1 | 1180 / 1346 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 100 × 90 | 1 | 1180 / 1180 | 1 | 0 | 1 | 1 | 0 | 0 | 0 |
| 100 × 150 | 1 | 1180 / 1346 | 6 | 6 | 7 | 6 | 6 | 0 | 0 |
| 100 × 150 | 1 | 1180 / 1180 | 4 | 4 | 4 | 0 | 4 | 0 | 0 |
| 500 × 36 | 1 | 1180 / 1346 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 500 × 36 | 1 | 1180 / 1180 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 100 × 36 | 1 | 1346 / 1346 | 1 | 0 | 3 | 1 | 0 | 0 | 0 |
| 100 × 36 | 5 | 1180 / 1346 | 3 | 0 | 2 | 3 | 0 | 0 | 0 |
| 100 × 90 | 5 | 1180 / 1346 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| **all 13 settings, of 130** | | | **21** | 15 | 44 | 17 | 10 | **0** | **0** |

* As it is, 21 of the 130 runs stalled, at 20 × 36, 100 × 36, 100 × 90
  and 100 × 150. The stalled runs' rates are the measured rows' (CI's
  figures from `docs/ya-relay-comparison.md`, 10.2, in brackets): 0.053,
  0.053, 0.054 and 0.054 MiB/s at 100 × 36 (0.052 to 0.056), 0.010 and
  0.013 at 20 × 36 (0.0102), 0.215 in all six at 100 × 150 (0.216).
* With all three fixes none of the 130 stalled, nor any of the 130 with
  smoltcp 0.14 as the requestor's TCP.
* The fixes of `front` and `overlap` together end every stall at 36 and
  90 ms; `overlap` alone makes them more frequent (44 of 130; 9 of 10 at
  20 × 36). At 150 ms it takes all three; `remove` alone where both ends'
  MSS are equal.
* With both ends' MSS equal (1180), the stalls at 36 ms go (100 × 36: 0 of
  10 against 4; 20 × 36: 0 against 2), those at 90 and 150 ms stay (1 and
  4 of 10). Not reproduced: one connection at 100 × 90 with the measured
  rows' MSS, slow in all three CI runs (0.133 MiB/s), here 0.52 to
  2.12 MiB/s; it stalled in one seed of ten with both ends' MSS equal
  (0.169).
* A range was removed from a full assembler (the code of the `remove`
  defect ran) only at 100 × 150: in the six runs that stalled with the
  measured rows' MSS and the four with both at 1180, in every variant of
  the old receiver.
* No byte any application read differed from what was sent, in any of the
  940 runs.

## A deeper bottleneck queue

The old receiver as it is, the bottleneck's queue at 1 300 000 bytes (as
deep as the 1 024 packets of the shipped row's stream-drop queue) instead
of one bandwidth-delay product; MSS 1180 / 1346:

| line | stalled of 10 | MiB/s, seeds 1 to 10 |
|---|---|---|
| 20 × 36 | 3 | 0.938 0.082 0.081 0.959 0.934 0.710 0.082 0.870 0.941 0.868 |
| 100 × 36 | 0 | 4.455 4.673 3.318 4.635 3.216 4.493 3.876 4.720 3.996 4.653 |
| 100 × 90 | 9 | 0.139 2.320 0.139 0.139 0.139 0.139 0.139 0.139 0.139 0.139 |
