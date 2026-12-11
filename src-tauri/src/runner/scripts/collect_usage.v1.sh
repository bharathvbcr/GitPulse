#!/bin/sh
# GitPulse remote runner: bounded token usage metadata reader (v1).
#
# Sent on stdin to `sh -s -- <launcher> <sid>`.
# Reads bounded bytes (<= 2 MiB) from remote Claude or Codex session logs
# belonging to `$HOME/.waylode-runner/worktrees/<sid>` and prints ONLY
# sanitized per-model token totals:
#   usage=<model> <input> <output> <cache_read> <cache_creation>
# Never prints raw prompt text, tool payloads, or code content.

main() {
  exec </dev/null
  set -eu
  launcher=${1:-}
  sid=${2:-}
  case "$launcher" in
    claude|codex) ;;
    *) exit 0 ;;
  esac
  case "$sid" in
    ????????????????) ;;
    *) exit 0 ;;
  esac
  command -v python3 >/dev/null 2>&1 || exit 0

  python3 - "$launcher" "$sid" "$HOME" <<'PY'
import json
import os
import re
import sys

launcher = sys.argv[1]
sid = sys.argv[2]
home = sys.argv[3]

if not re.fullmatch(r"[0-9a-f]{16}", sid):
    sys.exit(0)

MAX_FILES = 64
MAX_TOTAL_BYTES = 2 * 1024 * 1024
MAX_LINE_BYTES = 256 * 1024
WT_SUFFIX = f"/.waylode-runner/worktrees/{sid}"
SLUG_SUFFIX = f"worktrees-{sid}"
MODEL_RE = re.compile(r"[^A-Za-z0-9._:-]")


def sanitize_model(raw, fallback):
    if not isinstance(raw, str):
        return fallback
    cleaned = MODEL_RE.sub("", raw.strip())[:64]
    return cleaned or fallback


def as_int(val):
    if isinstance(val, bool):
        return 0
    if isinstance(val, int) and val > 0:
        return val
    if isinstance(val, float) and val > 0:
        return int(val)
    return 0


def collect_files(root_dir):
    if not os.path.isdir(root_dir):
        return []
    found = []
    for dirpath, _dirnames, filenames in os.walk(root_dir):
        for name in filenames:
            if not name.endswith(".jsonl"):
                continue
            full = os.path.join(dirpath, name)
            try:
                st = os.lstat(full)
                if not os.path.isfile(full) or os.path.islink(full):
                    continue
                found.append((st.st_mtime, full))
            except OSError:
                continue
    found.sort(key=lambda item: item[0], reverse=True)
    return [path for _, path in found[:MAX_FILES]]


totals = {}


def add_usage(model, inp, out, cache_read, cache_creation):
    if inp == 0 and out == 0 and cache_read == 0 and cache_creation == 0:
        return
    cur = totals.get(model)
    if cur is None:
        totals[model] = [inp, out, cache_read, cache_creation]
    else:
        cur[0] += inp
        cur[1] += out
        cur[2] += cache_read
        cur[3] += cache_creation


bytes_read = 0

if launcher == "claude":
    root = os.path.join(home, ".claude", "projects")
    seen_messages = {}
    anon_seq = 0
    for path in collect_files(root):
        if bytes_read >= MAX_TOTAL_BYTES:
            break
        parent_matches = os.path.basename(os.path.dirname(path)).endswith(SLUG_SUFFIX)
        file_matches = parent_matches
        try:
            with open(path, "rb") as fh:
                for raw_line in fh:
                    bytes_read += len(raw_line)
                    if bytes_read > MAX_TOTAL_BYTES:
                        break
                    if len(raw_line) > MAX_LINE_BYTES:
                        continue
                    try:
                        obj = json.loads(raw_line.decode("utf-8", "ignore"))
                    except Exception:
                        continue
                    if not isinstance(obj, dict):
                        continue
                    cwd = obj.get("cwd")
                    if isinstance(cwd, str) and cwd.rstrip("/").endswith(WT_SUFFIX):
                        file_matches = True
                    elif isinstance(cwd, str) and cwd and not cwd.rstrip("/").endswith(WT_SUFFIX):
                        continue
                    if not file_matches:
                        continue
                    msg = obj.get("message") if isinstance(obj.get("message"), dict) else {}
                    usage = msg.get("usage") if isinstance(msg.get("usage"), dict) else obj.get("usage")
                    if not isinstance(usage, dict):
                        continue
                    inp = as_int(usage.get("input_tokens"))
                    out = as_int(usage.get("output_tokens"))
                    cache_read = as_int(usage.get("cache_read_input_tokens"))
                    cache_creation = as_int(usage.get("cache_creation_input_tokens"))
                    if inp == 0 and out == 0 and cache_read == 0 and cache_creation == 0:
                        continue
                    model = sanitize_model(msg.get("model") or obj.get("model"), "claude-sonnet-4-6")
                    msg_id = msg.get("id") or obj.get("message_id")
                    if isinstance(msg_id, str) and msg_id.strip():
                        key = msg_id.strip()
                    else:
                        anon_seq += 1
                        key = f"_anon_{anon_seq}"
                    seen_messages[key] = (model, inp, out, cache_read, cache_creation)
        except OSError:
            continue
    for model, inp, out, cache_read, cache_creation in seen_messages.values():
        add_usage(model, inp, out, cache_read, cache_creation)

elif launcher == "codex":
    root = os.path.join(home, ".codex", "sessions")
    for path in collect_files(root):
        if bytes_read >= MAX_TOTAL_BYTES:
            break
        file_model = "gpt-4o"
        seen_responses = {}
        fallback_total = None
        matched_cwd = False
        try:
            with open(path, "rb") as fh:
                for idx, raw_line in enumerate(fh):
                    bytes_read += len(raw_line)
                    if bytes_read > MAX_TOTAL_BYTES:
                        break
                    if len(raw_line) > MAX_LINE_BYTES:
                        continue
                    try:
                        obj = json.loads(raw_line.decode("utf-8", "ignore"))
                    except Exception:
                        continue
                    if not isinstance(obj, dict):
                        continue
                    kind = obj.get("type")
                    payload = obj.get("payload") if isinstance(obj.get("payload"), dict) else {}
                    if kind == "session_meta":
                        cwd = payload.get("cwd")
                        if isinstance(cwd, str) and cwd.rstrip("/").endswith(WT_SUFFIX):
                            matched_cwd = True
                        else:
                            break
                        if payload.get("model"):
                            file_model = sanitize_model(payload.get("model"), file_model)
                        continue
                    if idx == 0 and not matched_cwd:
                        break
                    if not matched_cwd:
                        continue
                    if kind == "turn_context" and payload.get("model"):
                        file_model = sanitize_model(payload.get("model"), file_model)
                        continue
                    usage = payload.get("usage")
                    resp_id = payload.get("response_id")
                    if isinstance(usage, dict) and isinstance(resp_id, str) and resp_id.strip():
                        raw_inp = as_int(usage.get("input_tokens"))
                        cached = as_int(usage.get("cached_input_tokens"))
                        inp = max(0, raw_inp - cached)
                        out = as_int(usage.get("output_tokens"))
                        cache_write = as_int(usage.get("cache_write_input_tokens"))
                        model = sanitize_model(payload.get("model"), file_model)
                        seen_responses[resp_id.strip()] = (model, inp, out, cached, cache_write)
                        continue
                    if kind == "event_msg" and payload.get("type") == "token_count":
                        info = payload.get("info") if isinstance(payload.get("info"), dict) else {}
                        tot = info.get("total_token_usage") if isinstance(info.get("total_token_usage"), dict) else None
                        if tot is not None:
                            raw_inp = as_int(tot.get("input_tokens"))
                            cached = as_int(tot.get("cached_input_tokens"))
                            inp = max(0, raw_inp - cached)
                            out = as_int(tot.get("output_tokens"))
                            cache_write = as_int(tot.get("cache_write_input_tokens"))
                            fallback_total = (file_model, inp, out, cached, cache_write)
        except OSError:
            continue
        if not matched_cwd:
            continue
        if seen_responses:
            for model, inp, out, cached, cache_write in seen_responses.values():
                add_usage(model, inp, out, cached, cache_write)
        elif fallback_total is not None:
            add_usage(*fallback_total)

for model in sorted(totals.keys()):
    inp, out, cache_read, cache_creation = totals[model]
    sys.stdout.write(f"usage={model} {inp} {out} {cache_read} {cache_creation}\n")
PY
}

main "$@"
