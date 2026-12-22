#!/bin/zsh
# Runs each replay_models_prompt_N.txt through Antigravity (agy -p) from a neutral folder, saves raw replies.
# Public data only: commit subjects, file paths and function names from an open-source repository.
SRC="$(cd "$(dirname "$0")" && pwd)"
OUT="$SRC/agy_raw"
mkdir -p "$OUT"
cd /tmp || exit 1
for f in "$SRC"/replay_models_prompt_*.txt; do
  n="${f##*_}"; n="${n%.txt}"
  start=$(date +%s)
  ~/.local/bin/agy -p "$(cat "$f")" > "$OUT/reply_$n.txt" 2>"$OUT/err_$n.txt"
  echo "batch $n done in $(( $(date +%s) - start ))s" | tee -a "$OUT/timing.txt"
done
