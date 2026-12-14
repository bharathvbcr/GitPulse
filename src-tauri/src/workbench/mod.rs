//! Desktop workbench adapters layered on top of [`waylode_core::workbench`].

pub mod external_changes;
pub mod notifications;
pub mod terminal_run;

pub use waylode_core::workbench::*;

pub(crate) use crate::core_commands::announce_workbench as announce;
pub use crate::core_commands::{
    cmd_inbox_decompose_task, cmd_workbench_launch_terminal, cmd_workbench_register_repository,
    cmd_workbench_relink_repository, cmd_workbench_request,
};
