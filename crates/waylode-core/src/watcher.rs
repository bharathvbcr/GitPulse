pub mod vouch {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Instant;

    pub trait VoucherImpl: Send + Sync {
        fn cover(&self, now: Instant) -> Option<u64>;
        fn vouches(&self, epoch: u64, read_at: Instant, now: Instant) -> bool;
        fn witness(&self, previous: u64, epoch: u64, same: bool, now: Instant);
        fn may_keep(&self, porcelain: &[u8]) -> bool;
    }

    #[derive(Clone)]
    pub struct Voucher(pub Arc<dyn VoucherImpl>);

    impl std::fmt::Debug for Voucher {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Voucher")
        }
    }

    impl Voucher {
        pub fn cover(&self, now: Instant) -> Option<u64> {
            self.0.cover(now)
        }

        pub fn vouches(&self, epoch: u64, read_at: Instant, now: Instant) -> bool {
            self.0.vouches(epoch, read_at, now)
        }

        pub fn witness(&self, previous: u64, epoch: u64, same: bool, now: Instant) {
            self.0.witness(previous, epoch, same, now);
        }

        pub fn may_keep(&self, porcelain: &[u8]) -> bool {
            self.0.may_keep(porcelain)
        }

        pub fn same_watch(&self, other: &Voucher) -> bool {
            Arc::ptr_eq(&self.0, &other.0)
        }
    }

    pub fn voucher_for(canonical: &Path) -> Option<Voucher> {
        crate::host::watcher_hooks().and_then(|h| (h.voucher_for)(canonical))
    }
}

pub mod scan_watch {
    use std::path::Path;

    pub fn want(path: &Path) {
        if let Some(h) = crate::host::watcher_hooks() {
            (h.scan_watch_want)(path);
        }
    }
}

pub mod skip {
    pub fn summary() -> String {
        crate::host::watcher_hooks()
            .map(|h| (h.skip_summary)())
            .unwrap_or_default()
    }

    pub fn scan_summary() -> String {
        crate::host::watcher_hooks()
            .map(|h| (h.skip_scan_summary)())
            .unwrap_or_default()
    }

    pub fn summary_if_changed() -> Option<String> {
        crate::host::watcher_hooks().and_then(|h| (h.skip_summary_if_changed)())
    }
}
