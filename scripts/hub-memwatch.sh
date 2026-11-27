#!/bin/bash
# Sample the memory of the running opusdm-hub, to follow leaks and stalls.
#
# Usage: scripts/hub-memwatch.sh [INTERVAL_SECONDS [SNAP_EVERY_N_SAMPLES]]
#   INTERVAL_SECONDS       default 600
#   SNAP_EVERY_N_SAMPLES   default 6 (a gzipped smaps copy every N samples, 0 = never)
#
# Appends one line per sample to ./hub-memory.log (git-ignored), same columns
# as the older sampler, so the history continues:
#   time rss anon file shmem | arenas arenas_rss heap other_anon | nvidiactl |
#   gpu_nv gpu_i915 | threads gst_threads max_gst_n | fds
# All sizes in MB. `arenas` = anonymous regions aligned to 64 MB (glibc
# per-thread malloc arenas), `heap` = the [heap] (brk) region, `other_anon` =
# the remaining anonymous memory. Read-only: nothing is attached or signalled.
# Stops when the hub exits.

set -u

INTERVAL=${1:-600}
SNAP_EVERY=${2:-6}
LOG=hub-memory.log
SNAP_DIR=hub-memory-snaps
KEEP_SNAPS=48

PID=$(pgrep -x opusdm-hub | head -1)
[ -n "$PID" ] || { echo "opusdm-hub is not running" >&2; exit 1; }

mkdir -p "$SNAP_DIR"
echo "# memory sampler start $(date '+%F %T') hub pid $PID, interval ${INTERVAL}s, nproc $(nproc)" >> "$LOG"
echo "# columns (MB): time rss anon file shmem | arenas arenas_rss heap other_anon | nvidiactl | gpu_nv gpu_i915 | threads gst_threads max_gst_n | fds" >> "$LOG"

N=0
while kill -0 "$PID" 2>/dev/null; do
  # Totals from smaps_rollup, regions from smaps (one awk pass).
  SMAPS=$(awk '
    function mb(k) { return int(k / 1024) }
    /^[0-9a-f]+-[0-9a-f]+ / {
      split($1, a, "-"); start = strtonum("0x" a[1]); name = $6; anon = (NF < 6)
      end = strtonum("0x" a[2])
      # An arena heap is aligned to 64 MB; ignore small mappings aligned by chance.
      aligned = (start % 67108864 == 0 && (end - start) >= 4194304)
    }
    /^Rss:/ {
      if (name == "[heap]") heap += $2
      else if (name ~ /nvidiactl/) nv += $2
      else if (anon && aligned) { arenas++; arenas_rss += $2 }
      else if (anon) other += $2
    }
    END { printf "%d %d %d %d %d %d", arenas, mb(arenas_rss), mb(heap), mb(other), mb(nv), 0 }
  ' "/proc/$PID/smaps")
  read -r ARENAS ARENAS_RSS HEAP OTHER NV _ <<< "$SMAPS"

  read -r RSS ANON FILE SHMEM < <(awk '
    /^VmRSS/ {r=$2} /^RssAnon/ {a=$2} /^RssFile/ {f=$2} /^RssShmem/ {s=$2}
    END { printf "%d %d %d %d\n", r/1024, a/1024, f/1024, s/1024 }' "/proc/$PID/status")

  THREADS=$(ls "/proc/$PID/task" | wc -l)
  FDS=$(ls "/proc/$PID/fd" | wc -l)
  # GStreamer streaming threads are named like "multiqueue44:src", "vqueue:src".
  GST=0; MAXN=0
  for t in /proc/$PID/task/*; do
    c=$(cat "$t/comm" 2>/dev/null) || continue
    case "$c" in
      multiqueue*|queue*|vqueue*|aqueue*|typefind*|decodebin*|uridecodebin*|qtdemux*|matroskademux*|avdec*|vaapi*|va*:*|nv*:*)
        GST=$((GST+1))
        n=$(echo "$c" | grep -o '[0-9]\+' | head -1)
        [ -n "$n" ] && [ "$n" -gt "$MAXN" ] && MAXN=$n
        ;;
    esac
  done

  # GPU memory of the hub, when the tools exist (MiB; 0 when unknown).
  GPU_NV=$(nvidia-smi --query-compute-apps=pid,used_memory --format=csv,noheader,nounits 2>/dev/null \
           | awk -F', ' -v p="$PID" '$1 == p {print $2}' | head -1)
  GPU_I915=0  # not readable without root: kept so the columns match the old log

  echo "$(date '+%F %T') $RSS $ANON $FILE $SHMEM | $ARENAS $ARENAS_RSS $HEAP $OTHER | $NV | ${GPU_NV:-0} $GPU_I915 | $THREADS $GST $MAXN | $FDS" >> "$LOG"

  N=$((N+1))
  if [ "$SNAP_EVERY" -gt 0 ] && [ $((N % SNAP_EVERY)) -eq 1 ]; then
    gzip -c "/proc/$PID/smaps" > "$SNAP_DIR/smaps-$(date +%Y%m%d-%H%M%S)-$PID.gz"
    ls -1t "$SNAP_DIR"/smaps-*.gz | tail -n +$((KEEP_SNAPS+1)) | xargs -r rm -f
  fi
  sleep "$INTERVAL"
done
echo "# hub pid $PID gone at $(date '+%F %T')" >> "$LOG"
