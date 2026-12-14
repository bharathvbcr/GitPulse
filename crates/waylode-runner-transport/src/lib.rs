//! Shared SSH runner transport, per-machine reconnect supervisor, and async
//! Tokio tunnel actor consumed by both Waylode Primary (`GitPulse`) and Labs
//! (`GitPulse-labs`).

pub mod protocol;
pub mod ssh_policy;
pub mod supervisor;
pub mod tunnel;

pub use protocol::{
    HandshakeResult, RpcError, RpcRequest, RpcResponse, MAX_FRAME_BYTES, PROTOCOL_VERSION,
};
pub use ssh_policy::{
    classify_ssh_stderr, control_dir_in, format_known_hosts_option, scrubbed_env_names_from,
    sh_quote_posix, stderr_tail, valid_remote_dir, valid_ssh_destination, RefusalCode,
    RemotePosture, TransportCommandSpec, TransportRefusal, HARD_SSH_OPTIONS, KEEPALIVE_SSH_OPTIONS,
    REMOTE_GATED_BADGE, REMOTE_UNGATED_BADGE, UNIX_SSH_PATH, WINDOWS_OPENSSH_PATH,
};
pub use supervisor::{
    auth_backoff_delay, build_background_line_argv, build_interactive_signin_command,
    classify_disconnect, network_backoff_delay, DisconnectCause, HeartbeatVerdict,
    HeartbeatWatchdog, InteractiveSignInSpec, MachineConnectionState, MachineStatusSnapshot,
    MachineSupervisor, MachineSupervisorRegistry, ReconnectDecision, AUTH_BACKOFF_LADDER,
    DEFAULT_HEARTBEAT_PROBE_MS, DEFAULT_SILENCE_TIMEOUT_MS, INTERACTIVE_CONTROL_PERSIST_SECS,
    NETWORK_BACKOFF_INITIAL, NETWORK_BACKOFF_MAX,
};
pub use tunnel::{
    classify_ssh_disconnect, disconnect_cause_for_error, AsyncTransportStream,
    AsyncTunnelTransport, InteractiveSignInLauncher, InteractiveSignInRequest,
    MachineStateListener, ProcessSpawner, ReconnectPolicy, RemoteTunnelConfig,
    RemoteWorkspaceClient, SignInPtyHandle, SpawnedProcess, SshTunnelTransport, TransportStream,
    TunnelClock, TunnelError, TunnelStats, TunnelTransport, DEFAULT_RPC_TIMEOUT,
};
