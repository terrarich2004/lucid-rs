#!/usr/bin/env bash
set -euo pipefail

BIN="${1:-$HOME/.local/bin/lucid-rs}"
if [[ ! -x "$BIN" ]]; then
    echo "Binary not found/executable: $BIN" >&2
    exit 1
fi

echo "=== lucid-rs Benchmark Suite ($BIN) ==="
ls -lh "$BIN"

python3 - "$BIN" <<'PY'
import json, os, shlex, subprocess, sys, tempfile, time, shutil

bin_path = sys.argv[1]
use_hyperfine = shutil.which("hyperfine") is not None

cases = [
    ("audio-snapshot", [bin_path, "audio-snapshot"]),
    ("resolve-icons Papirus", [bin_path, "resolve-icons", "Papirus", "firefox", "code", "discord", "steam"]),
    ("resolve-icons FairyWren_Dark", [bin_path, "resolve-icons", "FairyWren_Dark", "firefox", "code", "discord", "steam"]),
    ("envtool-probe", [bin_path, "envtool-probe"]),
    ("envtool-icons", [bin_path, "envtool-icons"]),
    ("app-scan", [bin_path, "app-scan"]),
    ("sys-poll", [bin_path, "sys-poll"]),
    ("storage volumes", [bin_path, "storage", "volumes"]),
    ("netinfo", [bin_path, "netinfo"]),
]
if os.environ.get("LUCID_BENCH_MUTATE") == "1":
    cases.insert(7, ("render-templates --again", [bin_path, "render-templates", "--again"]))
else:
    print("  render-templates --again      : skipped (set LUCID_BENCH_MUTATE=1 to enable)")

for label, cmd in cases:
    if use_hyperfine:
        with tempfile.NamedTemporaryFile(suffix=".json", delete=False) as tf:
            tmp_json = tf.name
        try:
            subprocess.run(
                ["hyperfine", "--shell=none", "--warmup", "2", "--runs", "10", "--export-json", tmp_json, shlex.join(cmd)],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True
            )
            res = json.load(open(tmp_json))["results"][0]
            stats = res.get("summary", {}).get("time_wall_clock") or res
            mean_ms = stats["mean"] * 1000.0
            sd_ms = (stats.get("stddev") or 0.0) * 1000.0
            med_ms = (stats.get("median") or stats["mean"]) * 1000.0
            print(f"  {label:30s}: {med_ms:6.2f} ms median ({mean_ms:6.2f} ± {sd_ms:5.2f} ms)")
        finally:
            try:
                os.unlink(tmp_json)
            except OSError:
                pass
    else:
        ts = []
        for i in range(7):
            t0 = time.perf_counter()
            subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            dt = (time.perf_counter() - t0) * 1000.0
            if i >= 2:
                ts.append(dt)
        ts.sort()
        print(f"  {label:30s}: {ts[len(ts)//2]:7.2f} ms (median of 5)")

print("\n=== Live Quickshell + lucid-rs smaps_rollup ===")
qs_pid = subprocess.getoutput("pgrep -x quickshell | head -n1").strip()
if qs_pid:
    pids = subprocess.getoutput(f"ps -eo pid,ppid,comm | awk -v p={qs_pid} '$1==p || $2==p'").splitlines()
    tot_pss = 0.0
    tot_rss = 0.0
    for line in pids:
        pid, _, comm = line.split()[:3]
        try:
            with open(f"/proc/{pid}/smaps_rollup") as f:
                m = dict(l.split(":", 1) for l in f if ":" in l)
            rss = int(m["Rss"].split()[0]) / 1024.0
            pss = int(m["Pss"].split()[0]) / 1024.0
            tot_pss += pss
            tot_rss += rss
            print(f"  PID {pid:>6s} ({comm:12s}): PSS={pss:6.2f} MB  RSS={rss:6.2f} MB")
        except Exception:
            pass
    print(f"  TOTAL ({len(pids)} procs): PSS={tot_pss:6.2f} MB  RSS={tot_rss:6.2f} MB")
else:
    print("  quickshell not running")
PY
