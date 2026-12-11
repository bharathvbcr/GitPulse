pub mod foreground {
    pub fn describe_pids(pids: &[i32]) -> String {
        if let Some(f) = crate::host::terminal_describe_pids() {
            return f(pids);
        }
        pids.iter()
            .map(|pid| format!("pid {pid}"))
            .collect::<Vec<_>>()
            .join("; ")
    }
}
