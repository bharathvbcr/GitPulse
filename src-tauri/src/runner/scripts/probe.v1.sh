#!/bin/sh
# GitPulse remote runner: probe v1.
#
# Sent on stdin to `sh -s`; takes no arguments. Read-only except that it makes
# ~/.gitpulse-runner (mode 0700). Prints `key=value` lines between two marker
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

  printf 'GITPULSE-PROBE-BEGIN v1\n'

  emit os "$(uname -s 2>/dev/null | one_line)"
  emit arch "$(uname -m 2>/dev/null | one_line)"

  # The PATH a login shell has, so Homebrew and per-user installs are found the
  # way the person's own terminal finds them. Resolved once, here.
  login_shell="${SHELL:-/bin/sh}"
  [ -x "$login_shell" ] || login_shell=/bin/sh
  login_path=$("$login_shell" -lc 'printf %s "$PATH"' 2>/dev/null </dev/null | one_line)
  [ -n "$login_path" ] || login_path="$PATH"
  emit login_path "$login_path"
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

  # Free space under $HOME, in KiB (POSIX df).
  free_kib=$(df -Pk "$HOME" 2>/dev/null | awk 'NR==2 { print $4 }' | one_line)
  emit free_kib "$free_kib"

  # The runner's own folder, private to the person.
  runner_dir="$HOME/.gitpulse-runner"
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

  printf 'GITPULSE-PROBE-END\n'
}

main "$@"
