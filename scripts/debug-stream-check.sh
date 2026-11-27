#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 1 ]]; then
    echo "Usage: $0 <host_ip> [http_port=47822] [samples=5] [--interval <ms=500>]" >&2
    exit 1
fi

HOST_IP="$1"
HTTP_PORT="${2:-47822}"
SAMPLES="${3:-5}"
INTERVAL_MS="${DEBUG_STREAM_INTERVAL_MS:-500}"
if [[ "${4:-}" == "--interval" && -n "${5:-}" ]]; then
    INTERVAL_MS="$5"
fi
BASE_URL="http://${HOST_IP}:${HTTP_PORT}"
VIEWER_PORT="${REMOTERS_VIEWER_DEBUG_PORT:-47823}"
VIEWER_URL="http://127.0.0.1:${VIEWER_PORT}/api/debug/viewer"

python3 - "$BASE_URL" "$SAMPLES" "$INTERVAL_MS" "$VIEWER_URL" <<'PY'
import json
import sys
import time
import urllib.error
import urllib.request

base_url = sys.argv[1].rstrip("/")
samples = max(1, int(sys.argv[2]))
interval_ms = max(50, min(5000, int(sys.argv[3])))
viewer_url = sys.argv[4]

def fetch_json(url, timeout=2.0):
    req = urllib.request.Request(url, headers={"Accept": "application/json"})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))

def iter_host_samples():
    stream_url = f"{base_url}/api/debug/stream?interval_ms={interval_ms}"
    try:
        req = urllib.request.Request(stream_url, headers={"Accept": "application/x-ndjson"})
        with urllib.request.urlopen(req, timeout=max(3.0, interval_ms / 1000.0 + 2.0)) as resp:
            while True:
                line = resp.readline()
                if not line:
                    break
                text = line.decode("utf-8").strip()
                if text:
                    yield json.loads(text)
        return
    except urllib.error.HTTPError as exc:
        if exc.code != 404:
            raise

    # Fallback to polling /api/debug/stats if remote host predates NDJSON streaming.
    for idx in range(samples):
        if idx > 0:
            time.sleep(interval_ms / 1000.0)
        yield fetch_json(base_url + "/api/debug/stats", timeout=3.0)

header_printed = False
warnings = []
prev_erased = None
collected = 0

try:
    for data in iter_host_samples():
        if not header_printed:
            fmt = data.get("format") or {}
            enc = data.get("encoder") or {}
            print(
                f"Host {base_url} active={data.get('active')} "
                f"fmt={fmt.get('width', '?')}x{fmt.get('height', '?')}@{fmt.get('fps', '?')} "
                f"{fmt.get('codec', '?')}(hdr={fmt.get('hdr', False)}) "
                f"enc={enc.get('capture_backend', '-')}/{enc.get('encoder_backend', '-')} "
                f"preset={enc.get('preset', '-')} rc={enc.get('rc_mode', '-')} "
                f"mp={enc.get('multipass', '-')} vbv={enc.get('vbv_kb', '-')}KiB "
                f"ir={enc.get('intra_refresh', '-')} interval={interval_ms}ms"
            )
            print(
                f"{'#':>2} {'FPS':>6} {'Act/Tgt Mbps':>14} {'Frame KB (avg/p95/max)':>24} "
                f"{'QP (avg/p95/max)':>18} {'IDR10s':>6} {'EncMs':>7} {'RTTms':>7} "
                f"{'Loss':>6} {'FEC(rec/era/par%)':>18} {'CWND':>7} {'Drops':>6}"
            )
            header_printed = True

        collected += 1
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
            f"{collected:>2} {data.get('encode_fps', 0):>6.1f} "
            f"{act_mbps:>6.1f}/{tgt_mbps:<7.1f} "
            f"{frame_str:>24} {qp_str:>18} {idr10:>6} "
            f"{data.get('encode_ms_avg', 0):>7.2f} {rtt_ms:>7.2f} {lost:>6} "
            f"{fec_str:>18} {cwnd_str:>7} {drops:>6}"
        )
        if (data.get("qp_p95") or 0.0) > 32.0:
            warnings.append(f"sample {collected}: high QP p95 ({data.get('qp_p95')})")
        if idr10 > 2:
            warnings.append(f"sample {collected}: frequent IDRs ({idr10} in 10s)")
        if prev_erased is not None and fec_era > prev_erased:
            warnings.append(f"sample {collected}: FEC unrecoverable frames (+{fec_era - prev_erased})")
        prev_erased = fec_era
        if drops > 0:
            warnings.append(f"sample {collected}: frame drops detected ({drops})")
        if collected >= samples:
            break
except urllib.error.URLError as exc:
    print(f"ERROR: failed to reach {base_url}: {exc}", file=sys.stderr)
    sys.exit(1)

try:
    viewer = fetch_json(viewer_url, timeout=1.0)
    if viewer.get("active"):
        kf = viewer.get("keyframe_requests") or {}
        print(
            "\nViewer "
            f"peer={viewer.get('peer_addr')} pacing={viewer.get('pacing_mode')} "
            f"fps={viewer.get('fps', 0):.1f} video={viewer.get('video_mbps', 0):.1f}Mbps "
            f"DecMs={viewer.get('decode_ms', 0):.2f}/{viewer.get('decode_p95_ms', 0):.2f} "
            f"QMs={viewer.get('queue_ms', 0):.2f} JitMs={viewer.get('jitter_ms', 0):.2f} "
            f"PresMs(p95/max)={viewer.get('present_interval_p95_ms', 0):.2f}/{viewer.get('present_interval_max_ms', 0):.2f} "
            f"Stutters={viewer.get('present_stutters', 0)} "
            f"PQ={viewer.get('present_queue_depth', 0)}/{viewer.get('jitter_buffer_target_frames', 1)} "
            f"Drops(q/p/ovr)={viewer.get('dropped_decode_queue', 0)}/{viewer.get('dropped_pacer', 0)}/{viewer.get('dropped_slot_overwrite', 0)} "
            f"KFReq(out/reord/fec/evict/str)="
            f"{kf.get('output_full', 0)}/{kf.get('reorder_timeout', 0)}/{kf.get('fec_expired', 0)}/"
            f"{kf.get('fec_evicted', 0)}/{kf.get('stream_error', 0)}"
        )
except Exception:
    pass

events_payload = fetch_json(base_url + "/api/debug/events", timeout=2.0)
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
