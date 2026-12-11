#!/bin/sh
# GitPulse remote runner: snapshot a session's checkout (v1).
#
# Sent on stdin to `sh -s -- <git> <repo_key> <sid> <mode>`. <mode> is
# `snapshot` (commit the checkout's state through a temporary index, point
# refs/waylode/out/<sid> in the mirror at it, print `tip=`) or `peek` (print
# the tree only, change nothing). The checkout's own index, HEAD and branch are
# never touched, and no hook can run: the mirror's hooks path is /dev/null.

main() {
  exec </dev/null
  set -eu
  git=$1
  key=$2
  sid=$3
  mode=$4
  root="$HOME/.waylode-runner"
  mirror="$root/mirrors/$key.git"
  wt="$root/worktrees/$sid"
  umask 077

  [ -d "$wt" ] || { echo "the session's checkout is gone" >&2; exit 5; }
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/wl-collect.XXXXXX")
  trap 'rm -rf "$tmp"' EXIT
  GIT_INDEX_FILE="$tmp/index"
  export GIT_INDEX_FILE
  cd "$wt"

  head=$("$git" rev-parse --verify HEAD)
  "$git" read-tree HEAD
  "$git" add -A
  tree=$("$git" write-tree)
  head_tree=$("$git" rev-parse --verify 'HEAD^{tree}')

emit_usage() {
  usage_file="$1"
  wt_dir="$2"
  command -v python3 >/dev/null 2>&1 || return 0
  python3 - "$usage_file" "$wt_dir" 2>/dev/null <<'PY' || true
import glob, json, os, sys
usage_file, wt_dir = sys.argv[1], sys.argv[2]
inp = out = cr = cc = 0
model = ""
def add_usage(u):
    global inp, out, cr, cc
    if not isinstance(u, dict):
        return
    inp += int(u.get("input", u.get("input_tokens", 0)) or 0)
    out += int(u.get("output", u.get("output_tokens", 0)) or 0)
    cr += int(u.get("cache_read", u.get("cache_read_input_tokens", 0)) or 0)
    cc += int(u.get("cache_creation", u.get("cache_creation_input_tokens", 0)) or 0)
if os.path.isfile(usage_file):
    try:
        with open(usage_file, "r", encoding="utf-8") as f:
            d = json.load(f)
        if isinstance(d, dict):
            model = str(d.get("model") or "")
            add_usage(d.get("usage", d))
    except Exception:
        pass
if inp == 0 and out == 0 and cr == 0 and cc == 0:
    home = os.path.expanduser("~")
    wt_norm = os.path.realpath(wt_dir) if os.path.exists(wt_dir) else wt_dir
    for pattern in (
        os.path.join(home, ".claude", "projects", "*", "*.jsonl"),
        os.path.join(home, ".codex", "sessions", "**", "*.jsonl"),
    ):
        for p in glob.glob(pattern, recursive=True):
            try:
                if os.path.getsize(p) > 8 * 1024 * 1024:
                    continue
                with open(p, "r", encoding="utf-8", errors="ignore") as f:
                    text = f.read()
                if wt_norm not in text and wt_dir not in text:
                    continue
                for line in text.splitlines():
                    line = line.strip()
                    if not line.startswith("{"):
                        continue
                    rec = json.loads(line)
                    msg = rec.get("message") if isinstance(rec.get("message"), dict) else rec
                    if isinstance(msg, dict):
                        if not model and isinstance(msg.get("model"), str):
                            model = msg["model"]
                        add_usage(msg.get("usage"))
            except Exception:
                continue
if inp or out or cr or cc:
    print(f"usage_input={inp}")
    print(f"usage_output={out}")
    print(f"usage_cache_read={cr}")
    print(f"usage_cache_creation={cc}")
    if model:
        print(f"usage_model={model}")
PY
}

  if [ "$mode" = peek ]; then
    printf 'tree=%s\nhead=%s\n' "$tree" "$head"
    emit_usage "$root/sessions/$sid/usage.json" "$wt"
    return 0
  fi
  [ "$mode" = snapshot ] || { echo "unknown mode" >&2; exit 2; }

  if [ "$tree" = "$head_tree" ]; then
    tip=$head
  else
    tip=$("$git" -c user.name=GitPulse -c user.email=gitpulse@localhost -c commit.gpgsign=false \
      commit-tree "$tree" -p "$head" -m 'gitpulse runner snapshot')
  fi
  "$git" --git-dir="$mirror" update-ref "refs/waylode/out/$sid" "$tip"
  printf 'tip=%s\ntree=%s\nhead=%s\n' "$tip" "$tree" "$head"
  emit_usage "$root/sessions/$sid/usage.json" "$wt"
}

main "$@"
