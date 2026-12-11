//! Thread-pool sizing and macOS QoS scope guards (pure core, no tokio/Tauri).

/// Rayon threads for a host with `cpus` logical cores: half, rounded up, and
/// never fewer than one.
pub fn rayon_threads(cpus: usize) -> usize {
    cpus.div_ceil(2).max(1)
}

fn logical_cpus() -> usize {
    std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get)
}

#[must_use = "the class is restored when the scope is dropped"]
pub struct UtilityScope {
    #[cfg(target_os = "macos")]
    restore: Option<(u32, libc::c_int)>,
    #[cfg(target_os = "macos")]
    outer_origin: Option<(u32, libc::c_int)>,
}

#[cfg(target_os = "macos")]
thread_local! {
    static ORIGIN: std::cell::Cell<Option<(u32, libc::c_int)>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(target_os = "macos")]
pub const QOS_UTILITY: u32 = libc::qos_class_t::QOS_CLASS_UTILITY as u32;

#[cfg(target_os = "macos")]
pub fn current_thread_qos() -> Option<(u32, libc::c_int)> {
    let mut class: u32 = 0;
    let mut priority: libc::c_int = 0;
    let rc = unsafe {
        libc::pthread_get_qos_class_np(
            libc::pthread_self(),
            std::ptr::from_mut(&mut class).cast::<libc::qos_class_t>(),
            &mut priority,
        )
    };
    (rc == 0).then_some((class, priority))
}

#[cfg(target_os = "macos")]
fn set_current_thread_qos(class: u32, priority: libc::c_int) -> bool {
    use libc::qos_class_t as Q;
    let class = match class {
        c if c == Q::QOS_CLASS_USER_INTERACTIVE as u32 => Q::QOS_CLASS_USER_INTERACTIVE,
        c if c == Q::QOS_CLASS_USER_INITIATED as u32 => Q::QOS_CLASS_USER_INITIATED,
        c if c == Q::QOS_CLASS_UTILITY as u32 => Q::QOS_CLASS_UTILITY,
        c if c == Q::QOS_CLASS_BACKGROUND as u32 => Q::QOS_CLASS_BACKGROUND,
        _ => Q::QOS_CLASS_DEFAULT,
    };
    unsafe { libc::pthread_set_qos_class_self_np(class, priority) == 0 }
}

impl UtilityScope {
    pub fn enter() -> Self {
        #[cfg(target_os = "macos")]
        {
            let outer_origin = ORIGIN.get();
            let current = current_thread_qos().filter(|(class, _)| *class != QOS_UTILITY);
            let restore = current.filter(|_| set_current_thread_qos(QOS_UTILITY, 0));
            if restore.is_some() {
                ORIGIN.set(current);
            }
            Self {
                restore,
                outer_origin,
            }
        }
        #[cfg(not(target_os = "macos"))]
        Self {}
    }

    pub fn lower_for_life() {
        #[cfg(target_os = "macos")]
        set_current_thread_qos(QOS_UTILITY, 0);
    }
}

impl Drop for UtilityScope {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some((class, priority)) = self.restore {
            set_current_thread_qos(class, priority);
            ORIGIN.set(self.outer_origin);
        }
    }
}

#[must_use = "the thread is lowered again when the scope is dropped"]
pub struct UserFacingScope {
    #[cfg(target_os = "macos")]
    lifted: bool,
}

impl UserFacingScope {
    pub fn enter() -> Self {
        #[cfg(target_os = "macos")]
        {
            let lifted = ORIGIN
                .get()
                .is_some_and(|(class, priority)| set_current_thread_qos(class, priority));
            Self { lifted }
        }
        #[cfg(not(target_os = "macos"))]
        Self {}
    }
}

impl Drop for UserFacingScope {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if self.lifted {
            set_current_thread_qos(QOS_UTILITY, 0);
        }
    }
}

pub fn install_rayon_pool() -> Option<String> {
    let threads = rayon_threads(logical_cpus());
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(|index| format!("gitpulse-rayon-{index}"))
        .start_handler(|_| {
            UtilityScope::lower_for_life();
        })
        .build_global()
        .err()
        .map(|error| format!("rayon pool not sized to {threads} threads: {error}"))
}
