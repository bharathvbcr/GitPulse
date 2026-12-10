//! `dcgrep` — repository search, over a JSON-on-stdio boundary.
//!
//! Same contract as `dcstore` and `dcverify`, for the same reason: the Go
//! execution plane crosses to Rust by process rather than by cgo, so
//! `CGO_ENABLED=0`, simple cross-compilation and the single static binary all
//! survive, and a crash in the search engine cannot take the agent loop with it.
//!
//! It reads one JSON request on stdin and prints one JSON object on stdout.
//! A search it could not run is exit 2 with an error, never an empty match
//! list: an empty list means "this search ran and matched nothing", and no
//! caller may be allowed to read "could not run" as that.

use std::process::ExitCode;

fn main() -> ExitCode {
    dc_grep::cli::main()
}
