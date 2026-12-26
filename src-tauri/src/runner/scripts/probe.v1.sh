#!/bin/sh
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0

# GitPulse remote runner: probe v1.
#
# Sent on stdin to `sh -s`; takes no arguments. Read-only except that it makes
# ~/.waylode-runner (mode 0700). Prints `key=value` lines between two marker
# lines; the laptop ignores everything outside them and every key it does not
# know. It never prints the environment, a credential or a file's contents.
#
# The whole body is a function called on the last line, so the shell has read
# the entire script before anything runs and no command below can consume it.

main() {
  exec </dev/null
  set -u

  emit() { printf '%s=%s\n' "$1" "$2"; }
  one_line() { tr -d '\r' | head -n 1; }

  printf 'WAYLODE-PROBE-BEGIN v1\n'

  emit os "$(uname -s 2>/dev/null | one_line)"
  emit arch "$(uname -m 2>/dev/null | one_line)"

  # The PATH a login shell has, so Homebrew and per-user installs are found the
  # way the person's own terminal finds them. Resolved once, here.
  login_shell="${SHELL:-/bin/sh}"
  [ -x "$login_shell" ] || login_shell=/bin/sh
  # The PATH is printed on its own marked line and that line is selected, so a
  # banner or profile output before it (even one with no trailing newline), or
  # output from a logout file after it, is never taken for the PATH.
  login_path=$("$login_shell" -lc 'printf "\n__WL_PATH__%s\n" "$PATH"' 2>/dev/null </dev/null | tr -d '\r' | sed -n 's/^__WL_PATH__//p' | tail -n 1)
  [ -n "$login_path" ] || login_path="$PATH"
  emit login_path "$login_path"
  # What start.sh will actually have: PATH set to the login PATH ALONE must
  # still find the helpers it runs (cat, sleep, rm).
  helpers_missing=''
  for helper in cat sleep rm; do
    (PATH="$login_path"; command -v "$helper" >/dev/null 2>&1) || helpers_missing="$helpers_missing${helpers_missing:+,}$helper"
  done
  if [ -z "$helpers_missing" ]; then
    emit login_path_helpers ok
  else
    emit login_path_helpers "missing:$helpers_missing"
  fi
  PATH="$login_path:$PATH"
  export PATH

  absolute() {
    case "$1" in
      /*) printf '%s' "$1" ;;
      *) printf '' ;;
    esac
  }

  git_path=$(absolute "$(command -v git 2>/dev/null | one_line)")
  emit git_path "$git_path"
  if [ -n "$git_path" ]; then
    emit git_version "$("$git_path" --version 2>/dev/null | one_line)"
    exec_path=$("$git_path" --exec-path 2>/dev/null | one_line)
    receive=''
    upload=''
    if [ -n "$exec_path" ] && [ -x "$exec_path/git-receive-pack" ]; then receive="$exec_path/git-receive-pack"; fi
    if [ -n "$exec_path" ] && [ -x "$exec_path/git-upload-pack" ]; then upload="$exec_path/git-upload-pack"; fi
    if [ -z "$receive" ]; then receive=$(absolute "$(command -v git-receive-pack 2>/dev/null | one_line)"); fi
    if [ -z "$upload" ]; then upload=$(absolute "$(command -v git-upload-pack 2>/dev/null | one_line)"); fi
    emit git_receive_pack "$receive"
    emit git_upload_pack "$upload"
  fi

  tmux_path=$(absolute "$(command -v tmux 2>/dev/null | one_line)")
  emit tmux_path "$tmux_path"
  if [ -n "$tmux_path" ]; then
    emit tmux_version "$("$tmux_path" -V 2>/dev/null | one_line)"
  fi

  for tool in claude codex; do
    tool_path=$(absolute "$(command -v "$tool" 2>/dev/null | one_line)")
    emit "${tool}_path" "$tool_path"
    if [ -n "$tool_path" ]; then
      emit "${tool}_version" "$("$tool_path" --version 2>/dev/null | one_line)"
    fi
  done

  # Runs a vendor command for at most $1 seconds with no input, and returns its
  # exit code (a timeout is 124 with timeout(1), 143 without it). A command that
  # hangs must not hang the probe.
  bounded() {
    secs=$1
    shift
    if command -v timeout >/dev/null 2>&1; then
      timeout "$secs" "$@" </dev/null
      return $?
    fi
    "$@" </dev/null &
    cmd_pid=$!
    (sleep "$secs"; kill "$cmd_pid" 2>/dev/null) >/dev/null 2>&1 &
    guard_pid=$!
    wait "$cmd_pid" 2>/dev/null
    cmd_rc=$?
    kill "$guard_pid" 2>/dev/null
    return $cmd_rc
  }

  # Claude Code's sign-in is read from the EXIT CODE of `claude auth status`
  # (0 signed in, 1 signed out) and nothing it prints: no credential, no file
  # of the vendor's is read here, and its output is discarded.
  claude_bin=$(absolute "$(command -v claude 2>/dev/null | one_line)")
  if [ -n "$claude_bin" ]; then
    bounded 15 "$claude_bin" auth status >/dev/null 2>&1
    emit claude_auth_exit "$?"
    plugin_text=$(bounded 20 "$claude_bin" plugin list 2>/dev/null)
    emit claude_plugin_list_exit "$?"
    emit claude_plugins "$(printf '%s\n' "$plugin_text" | grep -o '[A-Za-z0-9._-]*@[A-Za-z0-9._-]*' | head -n 40 | tr '\n' ',' | sed 's/,$//')"
  fi

  # Waylode's own tools on the runner's login PATH: what the plugin's hooks and
  # MCP server run.
  waylode_tool() {
    wt_path=$(absolute "$(command -v "$1" 2>/dev/null | one_line)")
    emit "$2" "$wt_path"
    if [ -n "$wt_path" ]; then
      emit "$3" "$(bounded 10 "$wt_path" --version 2>/dev/null | one_line)"
    fi
  }
  waylode_tool waylode-hook waylode_hook_path waylode_hook_version
  waylode_tool waylode-mcp waylode_mcp_path waylode_mcp_version
  waylode_tool waylode-ptyd waylode_ptyd_path waylode_ptyd_version
  ptyd_path=$(absolute "$(command -v waylode-ptyd 2>/dev/null | one_line)")
  if [ -n "$ptyd_path" ]; then
    if bounded 10 "$ptyd_path" --help 2>&1 | grep -q 'connect'; then
      emit waylode_ptyd_connect yes
    else
      emit waylode_ptyd_connect no
    fi
  fi

  # Whether logind ends a login's processes at logout, which would take the
  # session's terminal host with it. Only read, and only where busctl exists;
  # empty when it could not be read. The answer is `b true` or `b false`.
  if command -v busctl >/dev/null 2>&1; then
    emit kill_user_processes "$(bounded 5 busctl get-property org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager KillUserProcesses 2>/dev/null | one_line)"
  fi

  # Free space under $HOME, in KiB (POSIX df).
  free_kib=$(df -Pk "$HOME" 2>/dev/null | awk 'NR==2 { print $4 }' | one_line)
  emit free_kib "$free_kib"

  # The runner's own folder, private to the person.
  runner_dir="$HOME/.waylode-runner"
  if (umask 077; mkdir -p "$runner_dir") 2>/dev/null && chmod 700 "$runner_dir" 2>/dev/null && [ -d "$runner_dir" ] && [ -w "$runner_dir" ]; then
    emit runner_dir ok
  else
    emit runner_dir fail
  fi

  # One-minute load average, advisory only.
  load1=''
  if [ -r /proc/loadavg ]; then
    load1=$(awk '{ print $1 }' /proc/loadavg 2>/dev/null | one_line)
  else
    load1=$(sysctl -n vm.loadavg 2>/dev/null | awk '{ gsub(/[{}]/, ""); print $1 }' | one_line)
  fi
  emit load1 "$load1"

  printf 'WAYLODE-PROBE-END\n'
}

main "$@"
