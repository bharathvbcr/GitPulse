pub mod repo_tuning {
    pub use crate::repo_tuning_index::index_file;
}

pub mod hygiene {
    pub mod global {
        use serde::{Deserialize, Serialize};

        fn default_max_target_clones() -> u32 {
            4
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub struct CloneBudget {
            #[serde(default = "default_max_target_clones")]
            pub max_target_clones: u32,
        }

        impl Default for CloneBudget {
            fn default() -> Self {
                Self {
                    max_target_clones: default_max_target_clones(),
                }
            }
        }

        pub fn clone_budget() -> CloneBudget {
            crate::host::storage_hooks()
                .map(|h| (h.clone_budget)())
                .unwrap_or_default()
        }
    }
}

pub mod commit_graph {
    use serde::{Deserialize, Serialize};
    use std::path::Path;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
    #[serde(rename_all = "snake_case")]
    pub enum CommitGraphState {
        Present,
        NoBloom,
        Stale,
        Missing,
        NoHistory,
        #[default]
        Unknown,
    }

    impl CommitGraphState {
        pub fn offers_write(self) -> bool {
            matches!(self, Self::Missing | Self::Stale | Self::NoBloom)
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
    #[serde(rename_all = "snake_case")]
    pub enum CommitGraphLayout {
        #[default]
        None,
        Single,
        Split,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct CommitGraphReport {
        pub state: CommitGraphState,
        pub layout: CommitGraphLayout,
        pub layers: u32,
        pub commits: Option<u64>,
        pub bloom: Option<bool>,
        pub head_covered: Option<bool>,
        pub note: Option<String>,
        #[serde(default)]
        pub write_in_flight: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct CommitGraphWritePlan {
        pub argv: Vec<String>,
        pub common_dir: String,
        pub state: CommitGraphState,
        pub timeout_secs: u64,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CommitGraphWriteOutcome {
        pub cancelled: bool,
        pub joined: bool,
        pub elapsed_ms: u64,
        pub report: CommitGraphReport,
        pub note: Option<String>,
    }

    pub fn inspect(repo: &Path, private: &Path, common: &Path) -> CommitGraphReport {
        if let Some(h) = crate::host::storage_hooks() {
            return (h.commit_graph_inspect)(repo, private, common);
        }
        CommitGraphReport {
            state: CommitGraphState::Unknown,
            note: Some("commit-graph inspection not registered in standalone core".into()),
            ..CommitGraphReport::default()
        }
    }
}
