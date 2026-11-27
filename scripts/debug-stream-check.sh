#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 1 ]]; then
    echo "Usage: $0 <host_ip> [http_port=47822] [samples=5]" >&2
    exit 1
fi

HOST_IP="$1"
HTTP_PORT="${2:-47822}"
SAMPLES="${3:-5}"
BASE_URL="http://${HOST_IP}:${HTTP_PORT}"

python3 - "$BASE_URL" "$SAMPLES" <<'PY'
import json
import sys
import time
import urllib.error
import urllib.request

base_url = sys.argv[1].rstrip("/")
samples = max(1, int(sys.argv[2]))

def fetch_json(path):
    req = urllib.request.Request(base_url + path, headers={"Accept": "application/json"})
    with urllib.request.urlopen(req, timeout=3.0) as resp:
        return json.loads(resp.read().decode("utf-8"))

try:
    initial = fetch_json("/api/debug/stats")
except urllib.error.URLError as exc:
    print(f"ERROR: failed to reach {base_url}/api/debug/stats: {exc}", file=sys.stderr)
    sys.exit(1)

fmt = initial.get("format") or {}
enc = initial.get("encoder") or {}
print(
    f"Host {base_url} active={initial.get('active')} "
    f"fmt={fmt.get('width', '?')}x{fmt.get('height', '?')}@{fmt.get('fps', '?')} "
    f"{fmt.get('codec', '?')}(hdr={fmt.get('hdr', False)}) "
    f"enc={enc.get('capture_backend', '-')}/{enc.get('encoder_backend', '-')} "
    f"preset={enc.get('preset', '-')} rc={enc.get('rc_mode', '-')} "
    f"mp={enc.get('multipass', '-')} vbv={enc.get('vbv_kb', '-')}KiB "
    f"ir={enc.get('intra_refresh', '-')}"
)
print(
    f"{'#':>2} {'FPS':>6} {'Act/Tgt Mbps':>14} {'Frame KB (avg/p95/max)':>24} "
    f"{'QP (avg/p95/max)':>18} {'IDR10s':>6} {'EncMs':>7} {'RTTms':>7} "
    f"{'Loss':>6} {'FEC(rec/era/par%)':>18} {'CWND':>7} {'Drops':>6}"
)

warnings = []
prev_erased = None
for i in range(samples):
    if i > 0:
        time.sleep(1.0)
    data = initial if i == 0 else fetch_json("/api/debug/stats")
    abr = data.get("abr") or {}
    tgt_mbps = (abr.get("applied_bps") or 0) / 1_000_000.0
    act_mbps = data.get("actual_bitrate_mbps") or 0.0
    peers = data.get("peers") or []
    rtt_ms = max((p.get("rtt_ms") or 0.0 for p in peers), default=0.0)
    lost = sum((p.get("lost_packets") or 0 for p in peers))
    fec_rec = sum((p.get("fec_recovered_frames") or 0 for p in peers))
    fec_era = sum((p.get("fec_erased_frames") or 0 for p in peers))
    fec_par = max((p.get("fec_parity_pct") or 0.0 for p in peers), default=0.0)
    cwnd_kb = min((p.get("cwnd_kb") or 0 for p in peers), default=0)
    drops = (data.get("fanout_drops_total") or 0) + sum(
        (p.get("queue_drops") or 0) + (p.get("transport_drops") or 0) for p in peers
    )
    frame_str = f"{data.get('frame_kb_avg', 0):.1f}/{data.get('frame_kb_p95', 0):.1f}/{data.get('frame_kb_max', 0):.1f}"
    qp_str = f"{data.get('qp_avg', 0):.1f}/{data.get('qp_p95', 0):.1f}/{data.get('qp_max', 0)}"
    fec_str = f"{fec_rec}/{fec_era}/{fec_par:.0f}%"
    cwnd_str = f"{cwnd_kb}K"
    idr10 = data.get("keyframes_last_10s", 0)
    print(
        f"{i + 1:>2} {data.get('encode_fps', 0):>6.1f} "
        f"{act_mbps:>6.1f}/{tgt_mbps:<7.1f} "
        f"{frame_str:>24} {qp_str:>18} {idr10:>6} "
        f"{data.get('encode_ms_avg', 0):>7.2f} {rtt_ms:>7.2f} {lost:>6} "
        f"{fec_str:>18} {cwnd_str:>7} {drops:>6}"
    )
    if (data.get("qp_p95") or 0.0) > 32.0:
        warnings.append(f"sample {i + 1}: high QP p95 ({data.get('qp_p95')})")
    if idr10 > 2:
        warnings.append(f"sample {i + 1}: frequent IDRs ({idr10} in 10s)")
    if prev_erased is not None and fec_era > prev_erased:
        warnings.append(f"sample {i + 1}: FEC unrecoverable frames (+{fec_era - prev_erased})")
    prev_erased = fec_era
    if drops > 0:
        warnings.append(f"sample {i + 1}: frame drops detected ({drops})")

events_payload = fetch_json("/api/debug/events")
events = events_payload.get("events") or []
print("\nRecent events (last 15):")
for ev in events[-15:]:
    print(f"  +{ev.get('uptime_ms', 0)}ms [{ev.get('kind', '?')}] {ev.get('detail', '')}")

if warnings:
    print("\nWARNINGS:")
    for w in warnings:
        print(f"  - {w}")
else:
    print("\nStatus: OK (no high QP, IDR storms, or drops detected in sampled window)")
PY
