//! Linux WebKitGTK software-rendering baseline with opt-in GPU acceleration.
//!
//! WebKitGTK's default DMA-BUF / GBM / Skia GPU path can SIGSEGV or stall on
//! Linux desktops and VMs depending on driver and compositor stacks. Pairing
//! `WEBKIT_DISABLE_DMABUF_RENDERER=0` with `WEBKIT_DMABUF_RENDERER_FORCE_SHM=1`,
//! `WEBKIT_SKIA_ENABLE_CPU_RENDERING=1`, and `LIBGL_ALWAYS_SOFTWARE=1` avoids
//! both the `AcceleratedBackingStore` SIGSEGV (seen with `=1`) and headless
//! GBM/Skia stalls (seen with `=0` alone).
//!
//! Call [`apply_linux_webkit_defaults`] while `main()` is still single-threaded
//! — before `pools::install_async_runtime()` or GTK initialization — so
//! `std::env::set_var` never races with worker threads.

use std::ffi::OsString;
use std::sync::OnceLock;

/// Validated SHM + CPU rendering defaults for Linux WebKitGTK launches.
pub const SOFTWARE_RENDERER_DEFAULTS: [(&str, &str); 4] = [
    ("WEBKIT_DISABLE_DMABUF_RENDERER", "0"),
    ("WEBKIT_DMABUF_RENDERER_FORCE_SHM", "1"),
    ("WEBKIT_SKIA_ENABLE_CPU_RENDERING", "1"),
    ("LIBGL_ALWAYS_SOFTWARE", "1"),
];

/// CLI flag that opts into hardware-accelerated WebKitGTK rendering on Linux.
pub const GPU_OPT_IN_FLAG: &str = "--gpu";

/// Environment variable that opts into hardware-accelerated WebKitGTK rendering on Linux.
pub const GPU_OPT_IN_ENV: &str = "WAYLODE_LINUX_GPU";

/// Selected Linux renderer startup mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxRendererMode {
    /// Default software SHM + CPU baseline applied.
    SoftwareDefault,
    /// Safe mode forced the software SHM + CPU baseline (overriding `--gpu` / `WAYLODE_LINUX_GPU`).
    SoftwareSafeMode,
    /// Caller opted into hardware GPU rendering via `--gpu` or `WAYLODE_LINUX_GPU=1`.
    GpuOptIn,
}

impl LinuxRendererMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SoftwareDefault => "software_default",
            Self::SoftwareSafeMode => "software_safe_mode",
            Self::GpuOptIn => "gpu_opt_in",
        }
    }
}

/// Pure plan produced from CLI args and caller environment before mutating env.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxRendererPlan {
    pub mode: LinuxRendererMode,
    pub gpu_requested: bool,
    pub safe_mode: bool,
    pub env_to_set: Vec<(&'static str, &'static str)>,
    pub preserved_overrides: Vec<&'static str>,
}

static APPLIED_PLAN: OnceLock<LinuxRendererPlan> = OnceLock::new();

fn is_truthy_os(value: Option<OsString>) -> bool {
    let Some(text) = value.and_then(|raw| raw.into_string().ok()) else {
        return false;
    };
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn is_truthy_compat_with(
    primary: &str,
    legacy: &str,
    get_env: &impl Fn(&str) -> Option<OsString>,
) -> bool {
    let effective = get_env(primary)
        .filter(|v| !v.is_empty())
        .or_else(|| get_env(legacy).filter(|v| !v.is_empty()));
    is_truthy_os(effective)
}

/// Computes which WebKitGTK/Mesa environment variables should be set on Linux.
///
/// Pure function so unit tests can verify every combination without mutating
/// process-global environment variables.
pub fn plan_linux_webkit_env(
    args: &[OsString],
    get_env: impl Fn(&str) -> Option<OsString>,
) -> LinuxRendererPlan {
    let safe_mode = args.iter().any(|a| a == "--safe-mode" || a == "--no-mods")
        || is_truthy_compat_with("WAYLODE_SAFE_MODE", "GITPULSE_SAFE_MODE", &get_env);
    let gpu_requested = args.iter().any(|a| a == GPU_OPT_IN_FLAG)
        || is_truthy_os(get_env(GPU_OPT_IN_ENV).filter(|v| !v.is_empty()));

    if gpu_requested && !safe_mode {
        return LinuxRendererPlan {
            mode: LinuxRendererMode::GpuOptIn,
            gpu_requested: true,
            safe_mode: false,
            env_to_set: Vec::new(),
            preserved_overrides: SOFTWARE_RENDERER_DEFAULTS
                .iter()
                .filter_map(|(key, _)| get_env(key).map(|_| *key))
                .collect(),
        };
    }

    let mut env_to_set = Vec::new();
    let mut preserved_overrides = Vec::new();
    for &(key, value) in &SOFTWARE_RENDERER_DEFAULTS {
        if get_env(key).is_some() {
            preserved_overrides.push(key);
        } else {
            env_to_set.push((key, value));
        }
    }

    let mode = if safe_mode {
        LinuxRendererMode::SoftwareSafeMode
    } else {
        LinuxRendererMode::SoftwareDefault
    };

    LinuxRendererPlan {
        mode,
        gpu_requested,
        safe_mode,
        env_to_set,
        preserved_overrides,
    }
}

/// Applies the Linux WebKitGTK software-rendering baseline to the current
/// process environment while single-threaded, before GTK or Tokio starts.
///
/// No-op on non-Linux targets.
#[cfg(target_os = "linux")]
pub fn apply_linux_webkit_defaults(args: &[OsString]) -> LinuxRendererPlan {
    let plan = plan_linux_webkit_env(args, |key| std::env::var_os(key));
    for &(key, value) in &plan.env_to_set {
        std::env::set_var(key, value);
    }
    let _ = APPLIED_PLAN.set(plan.clone());
    plan
}

/// No-op on non-Linux targets.
#[cfg(not(target_os = "linux"))]
pub fn apply_linux_webkit_defaults(_args: &[OsString]) -> LinuxRendererPlan {
    LinuxRendererPlan {
        mode: LinuxRendererMode::GpuOptIn,
        gpu_requested: false,
        safe_mode: false,
        env_to_set: Vec::new(),
        preserved_overrides: Vec::new(),
    }
}

/// Structured Linux renderer-mode metadata for web-process crash diagnostics.
pub fn renderer_metadata() -> serde_json::Value {
    renderer_metadata_with(APPLIED_PLAN.get(), |key| std::env::var(key).ok())
}

/// One-line Linux renderer-mode summary for app error logs.
pub fn renderer_summary() -> String {
    renderer_summary_with(APPLIED_PLAN.get(), |key| std::env::var(key).ok())
}

pub(crate) fn renderer_metadata_with(
    plan: Option<&LinuxRendererPlan>,
    get_env: impl Fn(&str) -> Option<String>,
) -> serde_json::Value {
    let mode = plan.map_or("unknown", |p| p.mode.as_str());
    let gpu_requested = plan.map(|p| p.gpu_requested);
    let safe_mode = plan.map(|p| p.safe_mode);
    let preserved_overrides: Vec<&str> = plan
        .map(|p| p.preserved_overrides.clone())
        .unwrap_or_default();
    let display_backend = match get_env("GDK_BACKEND") {
        Some(backend) if !backend.is_empty() => backend,
        _ if get_env("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) => "wayland".to_string(),
        _ if get_env("DISPLAY").is_some_and(|v| !v.is_empty()) => "x11".to_string(),
        _ => "unknown".to_string(),
    };
    serde_json::json!({
        "mode": mode,
        "gpu_requested": gpu_requested,
        "safe_mode": safe_mode,
        "preserved_overrides": preserved_overrides,
        "display_backend": display_backend,
        "env": {
            "WEBKIT_DISABLE_DMABUF_RENDERER": get_env("WEBKIT_DISABLE_DMABUF_RENDERER"),
            "WEBKIT_DMABUF_RENDERER_FORCE_SHM": get_env("WEBKIT_DMABUF_RENDERER_FORCE_SHM"),
            "WEBKIT_SKIA_ENABLE_CPU_RENDERING": get_env("WEBKIT_SKIA_ENABLE_CPU_RENDERING"),
            "LIBGL_ALWAYS_SOFTWARE": get_env("LIBGL_ALWAYS_SOFTWARE"),
            "GDK_BACKEND": get_env("GDK_BACKEND"),
        },
    })
}

pub(crate) fn renderer_summary_with(
    plan: Option<&LinuxRendererPlan>,
    get_env: impl Fn(&str) -> Option<String>,
) -> String {
    let mode = plan.map_or("unknown", |p| p.mode.as_str());
    let dmabuf = get_env("WEBKIT_DISABLE_DMABUF_RENDERER").unwrap_or_else(|| "unset".into());
    let shm = get_env("WEBKIT_DMABUF_RENDERER_FORCE_SHM").unwrap_or_else(|| "unset".into());
    let skia_cpu = get_env("WEBKIT_SKIA_ENABLE_CPU_RENDERING").unwrap_or_else(|| "unset".into());
    let libgl = get_env("LIBGL_ALWAYS_SOFTWARE").unwrap_or_else(|| "unset".into());
    let gdk = get_env("GDK_BACKEND").unwrap_or_else(|| "auto".into());
    format!(
        "linux renderer={mode} (GDK_BACKEND={gdk}, WEBKIT_DISABLE_DMABUF_RENDERER={dmabuf}, WEBKIT_DMABUF_RENDERER_FORCE_SHM={shm}, WEBKIT_SKIA_ENABLE_CPU_RENDERING={skia_cpu}, LIBGL_ALWAYS_SOFTWARE={libgl})"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn env_map(pairs: &[(&str, &str)]) -> HashMap<String, OsString> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), OsString::from(v)))
            .collect()
    }

    #[test]
    fn default_launch_sets_all_four_software_rendering_variables() {
        let env = env_map(&[]);
        let plan = plan_linux_webkit_env(&args(&[]), |k| env.get(k).cloned());
        assert_eq!(plan.mode, LinuxRendererMode::SoftwareDefault);
        assert!(!plan.gpu_requested);
        assert!(!plan.safe_mode);
        assert_eq!(plan.env_to_set, SOFTWARE_RENDERER_DEFAULTS.to_vec());
        assert!(plan.preserved_overrides.is_empty());
    }

    #[test]
    fn gpu_flag_skips_software_rendering_defaults() {
        let env = env_map(&[]);
        let plan = plan_linux_webkit_env(&args(&["--gpu"]), |k| env.get(k).cloned());
        assert_eq!(plan.mode, LinuxRendererMode::GpuOptIn);
        assert!(plan.gpu_requested);
        assert!(!plan.safe_mode);
        assert!(plan.env_to_set.is_empty());
    }

    #[test]
    fn waylode_linux_gpu_env_skips_software_rendering_defaults() {
        for truthy in ["1", "true", "TRUE", " yes ", "On"] {
            let env = env_map(&[(GPU_OPT_IN_ENV, truthy)]);
            let plan = plan_linux_webkit_env(&args(&[]), |k| env.get(k).cloned());
            assert_eq!(
                plan.mode,
                LinuxRendererMode::GpuOptIn,
                "expected {truthy:?} to opt into GPU"
            );
            assert!(plan.env_to_set.is_empty());
        }

        for falsy in ["", "0", "false", "no", "off"] {
            let env = env_map(&[(GPU_OPT_IN_ENV, falsy)]);
            let plan = plan_linux_webkit_env(&args(&[]), |k| env.get(k).cloned());
            assert_eq!(
                plan.mode,
                LinuxRendererMode::SoftwareDefault,
                "expected {falsy:?} to stay in software default"
            );
            assert_eq!(plan.env_to_set, SOFTWARE_RENDERER_DEFAULTS.to_vec());
        }
    }

    #[test]
    fn safe_mode_takes_precedence_over_gpu_flag_and_env() {
        let env = env_map(&[(GPU_OPT_IN_ENV, "1")]);
        let plan = plan_linux_webkit_env(&args(&["--gpu", "--safe-mode"]), |k| env.get(k).cloned());
        assert_eq!(plan.mode, LinuxRendererMode::SoftwareSafeMode);
        assert!(plan.gpu_requested);
        assert!(plan.safe_mode);
        assert_eq!(plan.env_to_set, SOFTWARE_RENDERER_DEFAULTS.to_vec());

        // `--safe-mode` alone with `WAYLODE_LINUX_GPU=1`
        let plan_env = plan_linux_webkit_env(&args(&["--safe-mode"]), |k| env.get(k).cloned());
        assert_eq!(plan_env.mode, LinuxRendererMode::SoftwareSafeMode);
        assert_eq!(plan_env.env_to_set, SOFTWARE_RENDERER_DEFAULTS.to_vec());

        // `WAYLODE_SAFE_MODE=1` with `--gpu`
        let safe_env = env_map(&[("WAYLODE_SAFE_MODE", "1")]);
        let plan_safe_env = plan_linux_webkit_env(&args(&["--gpu"]), |k| safe_env.get(k).cloned());
        assert_eq!(plan_safe_env.mode, LinuxRendererMode::SoftwareSafeMode);
        assert_eq!(
            plan_safe_env.env_to_set,
            SOFTWARE_RENDERER_DEFAULTS.to_vec()
        );
    }

    #[test]
    fn caller_supplied_webkit_and_libgl_overrides_are_preserved() {
        let env = env_map(&[
            ("WEBKIT_DISABLE_DMABUF_RENDERER", "1"),
            ("LIBGL_ALWAYS_SOFTWARE", "0"),
            ("WEBKIT_DISABLE_COMPOSITING_MODE", "1"),
        ]);
        let plan = plan_linux_webkit_env(&args(&[]), |k| env.get(k).cloned());
        assert_eq!(plan.mode, LinuxRendererMode::SoftwareDefault);
        assert_eq!(
            plan.env_to_set,
            vec![
                ("WEBKIT_DMABUF_RENDERER_FORCE_SHM", "1"),
                ("WEBKIT_SKIA_ENABLE_CPU_RENDERING", "1"),
            ]
        );
        assert_eq!(
            plan.preserved_overrides,
            vec!["WEBKIT_DISABLE_DMABUF_RENDERER", "LIBGL_ALWAYS_SOFTWARE"]
        );
    }

    #[test]
    fn renderer_metadata_and_summary_report_effective_linux_renderer_state() {
        let env: HashMap<String, String> = [
            ("WEBKIT_DISABLE_DMABUF_RENDERER", "0"),
            ("WEBKIT_DMABUF_RENDERER_FORCE_SHM", "1"),
            ("WEBKIT_SKIA_ENABLE_CPU_RENDERING", "1"),
            ("LIBGL_ALWAYS_SOFTWARE", "1"),
            ("GDK_BACKEND", "x11"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let plan = LinuxRendererPlan {
            mode: LinuxRendererMode::SoftwareDefault,
            gpu_requested: false,
            safe_mode: false,
            env_to_set: SOFTWARE_RENDERER_DEFAULTS.to_vec(),
            preserved_overrides: Vec::new(),
        };
        let meta = renderer_metadata_with(Some(&plan), |k| env.get(k).cloned());
        assert_eq!(meta["mode"], "software_default");
        assert_eq!(meta["display_backend"], "x11");
        assert_eq!(meta["env"]["WEBKIT_DISABLE_DMABUF_RENDERER"], "0");
        assert_eq!(meta["env"]["LIBGL_ALWAYS_SOFTWARE"], "1");

        let summary = renderer_summary_with(Some(&plan), |k| env.get(k).cloned());
        assert!(
            summary.contains("linux renderer=software_default"),
            "{summary}"
        );
        assert!(
            summary.contains("WEBKIT_DMABUF_RENDERER_FORCE_SHM=1"),
            "{summary}"
        );
        assert!(summary.contains("LIBGL_ALWAYS_SOFTWARE=1"), "{summary}");
    }
}
