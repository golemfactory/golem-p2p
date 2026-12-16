//! The claim of RESULTS.md in one setting: at 100 Mbit/s and 36 ms (seed 4)
//! the old requestor's download stalls after its first second, and with
//! the three fixes, or with smoltcp 0.14 as the receiver, it does not.
//! Each case runs the binary: the switches are read once per process.

use std::process::Command;

/// The run's MiB/s over 30 s, and its "too many holes" count.
fn run(extra: &[&str]) -> (f64, u64) {
    let out = Command::new(env!("CARGO_BIN_EXE_vpn-download-sim"))
        .args(["--rate-mbit", "100", "--rtt-ms", "36", "--vm-mtu", "1220"])
        .args([
            "--req-proc-us",
            "15",
            "--vm-proc-us",
            "10",
            "--jitter",
            "0.5",
        ])
        .args(["--seed", "4"])
        .args(extra)
        .env_remove("REPRO_FIX_FRONT")
        .env_remove("REPRO_FIX_OVERLAP")
        .env_remove("REPRO_FIX_REMOVE")
        .output()
        .expect("the simulation runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).expect("text");
    let field = |prefix: &str| -> &str {
        text.lines()
            .find_map(|l| l.strip_prefix(prefix))
            .unwrap_or_else(|| panic!("no line {prefix:?} in:\n{text}"))
    };
    assert!(
        field("bytes read that differ from what was sent: ").starts_with('0'),
        "{text}"
    );
    let rate = field("delivered ")
        .split(" = ")
        .nth(1)
        .and_then(|s| s.split(' ').next())
        .and_then(|s| s.parse().ok())
        .expect("a rate");
    let holes = field("too many holes (an assembler discarded a segment): ")
        .trim()
        .parse()
        .expect("a count");
    (rate, holes)
}

#[test]
fn the_old_receiver_stalls() {
    let (rate, holes) = run(&[]);
    assert!(rate < 0.06, "{rate} MiB/s");
    assert!(holes > 0);
}

#[test]
fn the_three_fixes_end_the_stall() {
    let (rate, _) = run(&["--fix", "front,overlap,remove"]);
    assert!(rate > 3.0, "{rate} MiB/s");
}

#[test]
fn smoltcp_014_as_the_receiver_does_not_stall() {
    // Its assembler (4 ranges) discards segments too, and recovers.
    let (rate, _) = run(&["--receiver", "014"]);
    assert!(rate > 3.0, "{rate} MiB/s");
}
