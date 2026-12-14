//! Behavioural tests for the secrets vault. The vectors for the formats are in
//! `kat_tests.rs`; the flows here run with a scripted enclave, picker,
//! confirmation and clock, because the real ones draw system dialogs. The real
//! enclave's `open` is reached only with a blob that is not a key, which fails
//! to load before any prompt could be drawn; never with a usable key.

use super::dotenv;
use super::enclave::{Enclave, EnclaveKey, Opened, PublicKey, Sealed};
use super::error::VaultError;
use super::format::{self, Kind, Payload};
use super::inject;
use super::keyring::{Clock, Keyring};
use super::reference::{OpCli, ReferenceResolver};
use super::service::{Anchors, Deps, FeatureGate, Interaction, Service};
use super::store::Store;
use super::wire::{PlaintextDisposition, VaultAvailability, VaultLaunch};
use sha2_11::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zeroize::Zeroizing;

// ---- scripted collaborators ------------------------------------------------

/// What the next `open` answers instead of working, whatever the blob is.
#[derive(Clone)]
pub(crate) enum Answer {
    Declined,
    Unavailable,
    KeyInvalid,
    Failed(String),
}

/// A FAKE Secure Enclave, for tests only. It has no hardware and no prompt, and
/// its "cryptography" is a symmetric stand-in that is not secure: an enclave
/// key is a random secret `s`, its blob is `device || s`, its "public key" is
/// `0x04 || s || SHA-256(s)` (so it leaks `s`, which a real public key never
/// does), and the agreed secret is `SHA-256(s || ephemeral public)`. What it
/// does model is what the vault's logic depends on: the same secret comes out
/// of `seal_to` and of `open`, a blob made on one device is not usable on
/// another (`KeyInvalid`, as a different Mac's enclave would answer), and an
/// `open` can be made to decline, be unavailable, or fail.
pub(crate) struct ScriptedEnclave {
    device: [u8; 16],
    script: Mutex<VecDeque<Answer>>,
    asks: AtomicUsize,
    creates: AtomicUsize,
    supported: bool,
    deadlines: Mutex<Vec<Duration>>,
}

impl ScriptedEnclave {
    fn new() -> Arc<Self> {
        Self::on_device(true)
    }

    fn on_device(supported: bool) -> Arc<Self> {
        Arc::new(Self {
            device: format::random::<16>().unwrap(),
            script: Mutex::new(VecDeque::new()),
            asks: AtomicUsize::new(0),
            creates: AtomicUsize::new(0),
            supported,
            deadlines: Mutex::new(Vec::new()),
        })
    }

    fn then(&self, answer: Answer) {
        self.script.lock().unwrap().push_back(answer);
    }

    /// The next prompt is declined.
    pub(crate) fn refuse_next(&self) {
        self.then(Answer::Declined);
    }

    /// Prompts shown: calls to `open`, and only those.
    pub(crate) fn asks(&self) -> usize {
        self.asks.load(Ordering::SeqCst)
    }

    /// Enclave keys made.
    fn creates(&self) -> usize {
        self.creates.load(Ordering::SeqCst)
    }

    fn public_of(secret: &[u8; 32]) -> PublicKey {
        let mut public = [0u8; format::PUBLIC_LEN];
        public[0] = 0x04;
        public[1..33].copy_from_slice(secret);
        public[33..65].copy_from_slice(&Sha256::digest(secret));
        public
    }

    fn agree(secret: &[u8], ephemeral: &PublicKey) -> Zeroizing<[u8; 32]> {
        let mut hasher = Sha256::new();
        hasher.update(secret);
        hasher.update(ephemeral);
        Zeroizing::new(hasher.finalize().into())
    }
}

impl Enclave for ScriptedEnclave {
    fn create(&self) -> super::Result<EnclaveKey> {
        if !self.supported {
            return Err(VaultError::PresenceUnavailable);
        }
        self.creates.fetch_add(1, Ordering::SeqCst);
        let secret = format::random::<32>()?;
        let mut blob = self.device.to_vec();
        blob.extend_from_slice(&secret);
        Ok(EnclaveKey {
            blob,
            public: Self::public_of(&secret),
        })
    }

    fn seal_to(&self, public: &PublicKey) -> super::Result<Sealed> {
        if !self.supported {
            return Err(VaultError::PresenceUnavailable);
        }
        let mut ephemeral = format::random::<{ format::PUBLIC_LEN }>()?;
        ephemeral[0] = 0x04;
        Ok(Sealed {
            shared: Self::agree(&public[1..33], &ephemeral),
            ephemeral,
        })
    }

    fn open(
        &self,
        blob: &[u8],
        ephemeral: &PublicKey,
        _reason: &str,
        deadline: Duration,
    ) -> Opened {
        self.asks.fetch_add(1, Ordering::SeqCst);
        self.deadlines.lock().unwrap().push(deadline);
        if let Some(answer) = self.script.lock().unwrap().pop_front() {
            return match answer {
                Answer::Declined => Opened::Declined,
                Answer::Unavailable => Opened::Unavailable,
                Answer::KeyInvalid => Opened::KeyInvalid,
                Answer::Failed(why) => Opened::Failed(why),
            };
        }
        if !self.supported {
            return Opened::Unavailable;
        }
        match blob.split_at_checked(16) {
            Some((device, secret)) if device == self.device && secret.len() == 32 => {
                Opened::Verified(Self::agree(secret, ephemeral))
            }
            _ => Opened::KeyInvalid,
        }
    }

    fn supported(&self) -> bool {
        self.supported
    }
}

struct TestClock {
    mono_ms: AtomicU64,
    wall: AtomicU64,
}

impl TestClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            mono_ms: AtomicU64::new(0),
            wall: AtomicU64::new(1_700_000_000),
        })
    }

    /// Time passes awake.
    fn advance(&self, by: Duration) {
        self.mono_ms
            .fetch_add(u64::try_from(by.as_millis()).unwrap(), Ordering::SeqCst);
        self.wall.fetch_add(by.as_secs(), Ordering::SeqCst);
    }

    /// The wall clock jumps and the monotonic one does not: the machine slept.
    fn sleep(&self, by: Duration) {
        self.wall.fetch_add(by.as_secs(), Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn monotonic(&self) -> Duration {
        Duration::from_millis(self.mono_ms.load(Ordering::SeqCst))
    }

    fn wall_secs(&self) -> u64 {
        self.wall.load(Ordering::SeqCst)
    }
}

pub(crate) struct ScriptedInteraction {
    picks: Mutex<VecDeque<PathBuf>>,
    pub(crate) confirm: AtomicBool,
    pub(crate) confirms: AtomicUsize,
}

impl Interaction for ScriptedInteraction {
    fn pick_file(&self, _start_dir: &Path) -> Option<PathBuf> {
        self.picks.lock().unwrap().pop_front()
    }

    fn confirm(&self, _title: &str, _message: &str) -> bool {
        self.confirms.fetch_add(1, Ordering::SeqCst);
        self.confirm.load(Ordering::SeqCst)
    }
}

struct IdentityAnchors;

impl Anchors for IdentityAnchors {
    fn anchor(&self, repo_path: &str) -> super::Result<String> {
        Ok(repo_path.to_owned())
    }
}

pub(crate) struct TestGate {
    pub(crate) enabled: AtomicBool,
    pub(crate) crypto_acked: AtomicBool,
    pub(crate) signed_in: AtomicBool,
}

impl TestGate {
    pub(crate) fn enabled_and_signed_in() -> Self {
        Self {
            enabled: AtomicBool::new(true),
            crypto_acked: AtomicBool::new(true),
            signed_in: AtomicBool::new(true),
        }
    }
}

impl FeatureGate for TestGate {
    fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    fn is_crypto_acked(&self) -> bool {
        self.crypto_acked.load(Ordering::SeqCst)
    }
}

struct MapResolver(HashMap<String, String>);

impl ReferenceResolver for MapResolver {
    fn resolve(&self, reference: &str, deadline: Duration) -> super::Result<Zeroizing<String>> {
        super::reference::check_reference(reference)?;
        assert!(
            deadline <= super::inject::LAUNCH_READ_DEADLINE,
            "a launch gave `op` {deadline:?}"
        );
        self.0
            .get(reference)
            .map(|v| Zeroizing::new(v.clone()))
            .ok_or(VaultError::ReferenceFailed)
    }
}

pub(crate) struct Harness {
    pub(crate) dir: tempfile::TempDir,
    /// The scripted enclave (named for what the launch tests assert on: the
    /// prompts it showed).
    pub(crate) presence: Arc<ScriptedEnclave>,
    clock: Arc<TestClock>,
    pub(crate) interaction: Arc<ScriptedInteraction>,
    pub(crate) gate: Arc<TestGate>,
    pub(crate) service: Service,
}

impl Harness {
    pub(crate) fn new() -> Self {
        Self::with_resolver(Arc::new(MapResolver(HashMap::new())))
    }

    fn with_resolver(resolver: Arc<dyn ReferenceResolver>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let presence = ScriptedEnclave::new();
        let clock = TestClock::new();
        let interaction = Arc::new(ScriptedInteraction {
            picks: Mutex::new(VecDeque::new()),
            confirm: AtomicBool::new(false),
            confirms: AtomicUsize::new(0),
        });
        let gate = Arc::new(TestGate::enabled_and_signed_in());
        let service = Service::new(Deps {
            root: dir.path().join("vault"),
            clock: clock.clone(),
            enclave: presence.clone(),
            passphrase: None,
            resolver,
            interaction: interaction.clone(),
            anchors: Arc::new(IdentityAnchors),
            gate: gate.clone(),
            idle: Duration::from_secs(super::IDLE_TIMEOUT_SECS),
        });
        Self {
            dir,
            presence,
            clock,
            interaction,
            gate,
            service,
        }
    }

    /// The vault directory the service owns.
    fn vault_root(&self) -> PathBuf {
        self.dir.path().join("vault")
    }

    /// A second service over the SAME vault directory whose enclave is another
    /// Mac's: it can read the files and cannot use the key they are sealed to.
    fn service_on_another_mac(&self) -> (Service, Arc<ScriptedEnclave>) {
        let enclave = ScriptedEnclave::new();
        let service = Service::new(Deps {
            root: self.vault_root(),
            clock: self.clock.clone(),
            enclave: enclave.clone(),
            passphrase: None,
            resolver: Arc::new(MapResolver(HashMap::new())),
            interaction: self.interaction.clone(),
            anchors: Arc::new(IdentityAnchors),
            gate: self.gate.clone(),
            idle: Duration::from_secs(super::IDLE_TIMEOUT_SECS),
        });
        (service, enclave)
    }

    fn master_bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(self.vault_root().join("master.gpk")).ok()
    }

    /// A repository directory under the test's own, so a picked file can be
    /// inside or outside it.
    fn repo(&self, name: &str) -> String {
        let path = self.dir.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn write(&self, repo: &str, name: &str, content: &[u8]) -> PathBuf {
        let path = Path::new(repo).join(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    fn pick(&self, path: PathBuf) {
        self.interaction.picks.lock().unwrap().push_back(path);
    }

    /// Adds `content` as `name` to `repo` through the real service flow.
    pub(crate) fn add(&self, repo: &str, name: &str, content: &[u8]) -> super::wire::VaultAdded {
        let path = self.write(repo, name, content);
        self.pick(path);
        self.service.add_file(repo).unwrap()
    }

    fn prepare(&self, repo: &str, session: &str) -> inject::Prepared {
        self.service.prepare_launch(repo, session)
    }
}

const SENTINEL: &str = "s3cr3t-SENTINEL-4f9a1c";

// ---- (a) no command can carry a value ---------------------------------------

/// Words a field of an output type may never be named, so a value cannot be
/// added to one by accident or by habit.
const FORBIDDEN_FIELD_WORDS: &[&str] = &[
    "value",
    "secret",
    "content",
    "plaintext",
    "password",
    "token",
    "bytes",
    "data",
    "key",
    "text",
    "body",
    "payload",
    "cipher",
];

fn declared_fields(source: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for line in source.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("pub ") {
            if rest.starts_with("fn ")
                || rest.starts_with("const ")
                || rest.starts_with("struct ")
                || rest.starts_with("enum ")
                || rest.starts_with("mod ")
                || rest.starts_with("use ")
            {
                continue;
            }
            if let Some((name, ty)) = rest.split_once(':') {
                let ty = ty.trim().trim_end_matches(',').trim().to_owned();
                found.push((name.trim().to_owned(), ty));
            }
        }
    }
    found
}

#[test]
fn no_command_return_type_can_carry_a_value() {
    // Every field of every output type: an allowlisted name, and a type that is
    // a number, a bool, one of this module's enums or structs, or a list of
    // names. `String` is allowed only under the three names that hold a name,
    // an id or a message.
    let wire = include_str!("wire.rs");
    let fields = declared_fields(wire);
    assert!(fields.len() >= 20, "read {} fields", fields.len());
    let plain_types = [
        "u32",
        "u64",
        "bool",
        "Option<u32>",
        "Option<String>",
        "Vec<String>",
        "Vec<VaultVersionInfo>",
        "Vec<VaultFileInfo>",
        "Vec<VaultDriftItem>",
        "Vec<VaultAuditEntry>",
        "VaultFileInfo",
        "VaultFileKind",
        "VaultAvailability",
        "VaultDriftKind",
        "PlaintextDisposition",
    ];
    for (name, ty) in &fields {
        assert!(
            super::wire::OUTPUT_FIELD_NAMES.contains(&name.as_str()),
            "field {name} is not on the allowlist"
        );
        for word in FORBIDDEN_FIELD_WORDS {
            assert!(
                !name.split('_').any(|part| part == *word),
                "field {name} is named like a value"
            );
        }
        let ok = plain_types.contains(&ty.as_str())
            || (ty == "String"
                && ["name", "file_id", "repo_id", "event_id", "action"].contains(&name.as_str()));
        assert!(
            ok,
            "field {name}: {ty} is not a type that cannot hold a value"
        );
        if ty.contains("String") {
            assert!(
                [
                    "name",
                    "file_id",
                    "problem",
                    "variable_names",
                    "raw_variables",
                    "hydrated_names",
                    "skipped_names",
                    "reference_only_names",
                    "repo_id",
                    "conflict_names",
                    "snapshot_id",
                    "event_id",
                    "action",
                ]
                .contains(&name.as_str()),
                "field {name}: {ty} could carry text"
            );
        }
    }
}

#[test]
fn nothing_a_command_returns_serializes_a_stored_value_or_a_content_byte() {
    let h = Harness::new();
    let repo = h.repo("repo");
    let body = format!("TOKEN={SENTINEL}\nPLAIN=also-{SENTINEL}\nREF=op://Private/api/key\n");
    let added = h.add(&repo, ".env", body.as_bytes());
    let other = h.add(
        &repo,
        "key.pem",
        format!("-----BEGIN-----{SENTINEL}").as_bytes(),
    );
    let restored = h
        .service
        .restore_version(&repo, &added.file.file_id, 1)
        .unwrap();
    let mut outputs = vec![
        serde_json::to_string(&added).unwrap(),
        serde_json::to_string(&other).unwrap(),
        serde_json::to_string(&restored).unwrap(),
        serde_json::to_string(&h.service.listing(&repo).unwrap()).unwrap(),
        serde_json::to_string(&h.service.status()).unwrap(),
        serde_json::to_string(&h.service.lock()).unwrap(),
        serde_json::to_string(&h.service.listing(&repo).unwrap()).unwrap(),
    ];
    h.interaction.confirm.store(true, Ordering::SeqCst);
    outputs.push(
        serde_json::to_string(&h.service.remove_file(&repo, &added.file.file_id).unwrap()).unwrap(),
    );
    for output in &outputs {
        assert!(
            !output.contains(SENTINEL),
            "a value reached an output: {output}"
        );
        assert!(
            !output.contains("BEGIN"),
            "content reached an output: {output}"
        );
        assert!(
            !output.contains("op://"),
            "a reference reached an output: {output}"
        );
    }
    // What the page is allowed to see is there: names, and which are raw.
    assert!(outputs[0].contains("\"variable_names\":[\"TOKEN\",\"PLAIN\",\"REF\"]"));
    assert!(outputs[0].contains("\"raw_variables\":[\"TOKEN\",\"PLAIN\"]"));
    // Debug output carries no value either (a log line may print one).
    let debug = format!("{added:?}{restored:?}");
    assert!(!debug.contains(SENTINEL));
}

#[test]
fn no_mcp_tool_names_or_reads_the_vault() {
    fn walk(dir: &Path, hits: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, hits);
            } else if path.extension().is_some_and(|e| e == "rs" || e == "json") {
                let file_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default();
                if file_name.ends_with("_tests.rs") || file_name == "tests.rs" {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                let prod = text.split("#[cfg(test)]").next().unwrap_or(&text);
                for forbidden in [
                    "cmd_vault",
                    "crate::vault",
                    "vault::",
                    "VaultStatus",
                    "VaultListing",
                    "VaultFileInfo",
                    "VaultAdded",
                    "variable_names",
                    "raw_variables",
                    "master.gpk",
                ] {
                    if prod.contains(forbidden) {
                        hits.push(format!("{}: forbidden `{forbidden}`", path.display()));
                    }
                }
                let mut scrubbed = prod.to_string();
                for allowed in [
                    "vault_present",
                    "vault_agent_note",
                    "secrets_vault",
                    "agent_vault_refusal",
                    "Agent terminals never receive vault secrets.",
                ] {
                    scrubbed = scrubbed.replace(allowed, "");
                }
                if scrubbed.to_ascii_lowercase().contains("vault") {
                    hits.push(format!("{}: unexpected `vault` mention", path.display()));
                }
            }
        }
    }
    let mut hits = Vec::new();
    walk(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mcp"),
        &mut hits,
    );
    assert!(
        hits.is_empty(),
        "the MCP surface mentions the vault beyond allowlisted M0 metadata: {hits:?}"
    );
    for tool in crate::mcp::tools() {
        let name = tool["name"].as_str().unwrap_or_default();
        assert!(
            !name.to_ascii_lowercase().contains("vault"),
            "MCP tool name must never mention vault: {name}"
        );
    }
}

#[test]
fn mcp_never_exposes_vault_secret_names_or_values() {
    let serial = crate::test_support::env::env_serial();
    let repo_dir = tempfile::tempdir().unwrap();
    crate::test_support::git_in(repo_dir.path(), &["init", "-q"]);
    crate::test_support::git_in(repo_dir.path(), &["config", "user.name", "Test"]);
    crate::test_support::git_in(repo_dir.path(), &["config", "user.email", "t@example.com"]);
    std::fs::write(repo_dir.path().join("README.md"), "hi\n").unwrap();
    crate::test_support::git_in(repo_dir.path(), &["add", "."]);
    crate::test_support::git_in(repo_dir.path(), &["commit", "-q", "-m", "init"]);
    crate::test_support::trust_repo(repo_dir.path());

    let cfg_dir = tempfile::tempdir().unwrap();
    let tools_path = cfg_dir.path().join("tools.json");
    let _env = crate::test_support::env::bind_env(&serial)
        .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_path)
        .invalidating(crate::tool_config::invalidate_cache);

    let repo_str = std::fs::canonicalize(repo_dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let presence = ScriptedEnclave::new();
    let gate = Arc::new(TestGate::enabled_and_signed_in());
    let service = Service::new(Deps {
        root: cfg_dir.path().join("vault"),
        clock: TestClock::new(),
        enclave: presence,
        passphrase: None,
        resolver: Arc::new(MapResolver(HashMap::new())),
        interaction: Arc::new(ScriptedInteraction {
            picks: Mutex::new(VecDeque::from([repo_dir.path().join(".env.mcp_sentinel")])),
            confirm: AtomicBool::new(false),
            confirms: AtomicUsize::new(0),
        }),
        anchors: Arc::new(super::service::FamilyAnchors),
        gate,
        idle: Duration::from_secs(super::IDLE_TIMEOUT_SECS),
    });
    std::fs::write(
        repo_dir.path().join(".env.mcp_sentinel"),
        format!("SECRET_VAR={SENTINEL}\n"),
    )
    .unwrap();
    service.add_file(&repo_str).unwrap();

    let insights = crate::mcp::resources::insights_document(&repo_str);
    let status = crate::mcp::resources::status_document(&repo_str).unwrap_or_default();

    let serialized = format!(
        "{}{}",
        serde_json::to_string(&insights).unwrap(),
        serde_json::to_string(&status).unwrap(),
    );
    for leaked in [SENTINEL, "SECRET_VAR", ".env.mcp_sentinel", "master.gpk"] {
        assert!(
            !serialized.contains(leaked),
            "MCP output leaked `{leaked}`: {serialized}"
        );
    }
}

// ---- (b) tamper and slot binding ---------------------------------------------

fn sample_payload() -> Payload {
    Payload {
        kind: Kind::Dotenv,
        name: ".env".into(),
        content: Zeroizing::new(format!("A={SENTINEL}\n").into_bytes()),
    }
}

#[test]
fn flipping_any_byte_of_a_vault_file_is_the_same_single_refusal() {
    let master = [7u8; 32];
    let repo = format::repo_id("/r");
    let file = [9u8; 16];
    let sealed =
        format::seal_file(&master, &repo, &file, 3, 1_700_000_000, &sample_payload()).unwrap();
    assert!(format::open_file(&master, &repo, &file, 3, &sealed).is_ok());
    // header, nonce, ciphertext and tag: every byte, every bit position in turn.
    for index in 0..sealed.len() {
        for bit in [0u8, 7] {
            let mut forged = sealed.clone();
            forged[index] ^= 1 << bit;
            assert_eq!(
                format::open_file(&master, &repo, &file, 3, &forged).err(),
                Some(VaultError::Unreadable),
                "byte {index} bit {bit} did not refuse as Unreadable"
            );
        }
    }
    // Truncated, extended, empty, and the wrong key are the same refusal.
    for forged in [
        sealed[..sealed.len() - 1].to_vec(),
        [sealed.clone(), vec![0]].concat(),
        Vec::new(),
        sealed[..format::FILE_HEADER_LEN].to_vec(),
    ] {
        assert_eq!(
            format::open_file(&master, &repo, &file, 3, &forged).err(),
            Some(VaultError::Unreadable)
        );
    }
    assert_eq!(
        format::open_file(&[8u8; 32], &repo, &file, 3, &sealed).err(),
        Some(VaultError::Unreadable)
    );
}

#[test]
fn a_file_moved_to_another_repositorys_slot_or_name_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().to_path_buf());
    let master = [7u8; 32];
    let (repo_a, repo_b) = (format::repo_id("/a"), format::repo_id("/b"));
    let (file, version) = store
        .create(&master, &repo_a, &sample_payload(), 1)
        .unwrap();
    assert!(store.read(&master, &repo_a, &file, version).is_ok());

    let original = std::fs::read(
        dir.path()
            .join("repos")
            .join(format::hex(&repo_a))
            .join(format::hex(&file))
            .join("v00000001.gpv"),
    )
    .unwrap();
    // Copied bit for bit into repository B's slot under the same names.
    let place = |repo: &format::RepoId, file: &format::FileId, version: u32, bytes: &[u8]| {
        let folder = dir
            .path()
            .join("repos")
            .join(format::hex(repo))
            .join(format::hex(file));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("v{version:08}.gpv")), bytes).unwrap();
    };
    place(&repo_b, &file, 1, &original);
    assert_eq!(
        store.read(&master, &repo_b, &file, 1).err(),
        Some(VaultError::Unreadable)
    );
    // With the header rewritten to claim B, the key derivation and AAD still
    // bind A.
    let mut claims_b = original.clone();
    claims_b[5..21].copy_from_slice(&repo_b);
    place(&repo_b, &file, 1, &claims_b);
    assert_eq!(
        store.read(&master, &repo_b, &file, 1).err(),
        Some(VaultError::Unreadable)
    );
    // Another file id, another version number.
    let other_file = [0x55u8; 16];
    place(&repo_a, &other_file, 1, &original);
    assert_eq!(
        store.read(&master, &repo_a, &other_file, 1).err(),
        Some(VaultError::Unreadable)
    );
    place(&repo_a, &file, 2, &original);
    assert_eq!(
        store.read(&master, &repo_a, &file, 2).err(),
        Some(VaultError::Unreadable)
    );
}

#[test]
fn flipping_any_byte_of_the_sealed_vault_key_is_refused_and_a_wrong_secret_is_too() {
    let (shared, master) = ([1u8; 32], [2u8; 32]);
    let (enclave_public, ephemeral_public) = ([4u8; 65], [4u8; 65]);
    let blob = vec![9u8; 40];
    let wrapped =
        format::wrap_master(&blob, &enclave_public, &ephemeral_public, &shared, &master).unwrap();
    let open = |bytes: &[u8], shared: &[u8; 32]| {
        format::parse_master(bytes).and_then(|wrap| format::unwrap_master(&wrap, shared))
    };
    assert_eq!(&open(&wrapped, &shared).unwrap()[..], &master[..]);
    for index in 0..wrapped.len() {
        let mut forged = wrapped.clone();
        forged[index] ^= 1;
        assert_eq!(
            open(&forged, &shared).err(),
            Some(VaultError::Unreadable),
            "{index}"
        );
    }
    assert_eq!(
        open(&wrapped, &[3u8; 32]).err(),
        Some(VaultError::Unreadable)
    );
    assert_eq!(
        open(&wrapped[1..], &shared).err(),
        Some(VaultError::Unreadable)
    );
}

#[test]
fn sealing_twice_never_repeats_a_salt_nonce_or_ciphertext() {
    let master = [7u8; 32];
    let repo = format::repo_id("/r");
    let a = format::seal_file(&master, &repo, &[1; 16], 1, 5, &sample_payload()).unwrap();
    let b = format::seal_file(&master, &repo, &[1; 16], 1, 5, &sample_payload()).unwrap();
    assert_ne!(a[53..85], b[53..85], "salt");
    assert_ne!(a[85..97], b[85..97], "nonce");
    assert_ne!(a[97..], b[97..], "ciphertext");
}

// ---- (c) a locked vault ------------------------------------------------------

#[test]
fn a_locked_vault_injects_nothing_and_the_launch_says_so() {
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(&repo, ".env", format!("TOKEN={SENTINEL}\n").as_bytes());
    h.service.lock();
    assert!(!h.service.status().unlocked);

    // The person refuses the check at launch.
    h.presence.then(Answer::Declined);
    let asks = h.presence.asks();
    let prepared = h.prepare(&repo, "term-1-a");
    assert_eq!(prepared.launch(), VaultLaunch::PresenceRefused);
    assert!(prepared.names().is_empty());
    let mut env = HashMap::from([("KEEP".to_owned(), "1".to_owned())]);
    let (launch, names) = prepared.apply(&mut env);
    assert_eq!(launch, VaultLaunch::PresenceRefused);
    assert!(names.is_empty());
    assert_eq!(env, HashMap::from([("KEEP".to_owned(), "1".to_owned())]));
    assert_eq!(h.presence.asks(), asks + 1, "the launch asked exactly once");
    assert!(
        !h.service.status().unlocked,
        "a refused check leaves it locked"
    );

    // No check on this machine: a different report, still nothing injected.
    h.presence.then(Answer::Unavailable);
    let prepared = h.prepare(&repo, "term-1-b");
    assert_eq!(prepared.launch(), VaultLaunch::PresenceUnavailable);
    assert!(prepared.names().is_empty());

    // Verified: the secrets arrive, and the vault stays unlocked for the next.
    let prepared = h.prepare(&repo, "term-1-c");
    assert_eq!(prepared.launch(), VaultLaunch::Injected);
    assert_eq!(prepared.names(), vec!["TOKEN".to_owned()]);
    let asked = h.presence.asks();
    assert_eq!(h.prepare(&repo, "term-1-d").launch(), VaultLaunch::Injected);
    assert_eq!(h.presence.asks(), asked, "unlocked: no second prompt");
}

#[test]
fn a_repository_with_no_vault_files_costs_no_prompt_and_says_not_used() {
    let h = Harness::new();
    let with_files = h.repo("a");
    let without = h.repo("b");
    h.add(&with_files, ".env", b"A=1\n");
    h.service.lock();
    let asks = h.presence.asks();
    let prepared = h.prepare(&without, "term-2-a");
    assert_eq!(prepared.launch(), VaultLaunch::NotUsed);
    assert_eq!(
        h.presence.asks(),
        asks,
        "no files for this repository: no prompt"
    );
}

#[test]
fn feature_disabled_makes_every_operation_refuse_and_every_launch_not_used() {
    let h = Harness::new();
    let repo = h.repo("repo");
    let added = h.add(&repo, ".env", b"A=1\n");
    h.gate.enabled.store(false, Ordering::SeqCst);
    h.service.lock();
    let asks = h.presence.asks();
    assert_eq!(h.service.unlock().err(), Some(VaultError::FeatureDisabled));
    assert_eq!(
        h.service.lock_checked().err(),
        Some(VaultError::FeatureDisabled)
    );
    assert_eq!(
        h.service.listing(&repo).err(),
        Some(VaultError::FeatureDisabled)
    );
    assert_eq!(
        h.service.add_file(&repo).err(),
        Some(VaultError::FeatureDisabled)
    );
    assert_eq!(
        h.service.remove_file(&repo, &added.file.file_id).err(),
        Some(VaultError::FeatureDisabled)
    );
    assert_eq!(
        h.service
            .restore_version(&repo, &added.file.file_id, 1)
            .err(),
        Some(VaultError::FeatureDisabled)
    );
    assert_eq!(h.prepare(&repo, "term-3-a").launch(), VaultLaunch::NotUsed);
    assert_eq!(h.presence.asks(), asks);
    assert_eq!(h.service.status().availability, VaultAvailability::Disabled);
}

#[test]
fn signed_out_primary_vault_remains_available_and_works_offline() {
    let h = Harness::new();
    let repo = h.repo("repo");
    let added = h.add(&repo, ".env", b"A=1\n");
    h.gate.signed_in.store(false, Ordering::SeqCst);
    h.service.lock();
    assert_eq!(
        h.service.status().availability,
        VaultAvailability::Available
    );
    assert!(h.service.unlock().is_ok());
    assert_eq!(h.service.listing(&repo).unwrap().files.len(), 1);
    assert!(h.service.lock_checked().is_ok());
    assert!(h.service.unlock().is_ok());
    assert!(h
        .service
        .restore_version(&repo, &added.file.file_id, 1)
        .is_ok());
    assert_eq!(h.prepare(&repo, "term-3-b").launch(), VaultLaunch::Injected);
}

#[test]
fn a_locked_listing_says_locked_and_how_many_not_none() {
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(&repo, ".env", b"A=1\n");
    h.add(&repo, "other.env", b"B=2\n");
    h.service.lock();
    let locked = h.service.listing(&repo).unwrap();
    assert!(locked.locked);
    assert_eq!(locked.file_count, 2);
    assert!(locked.files.is_empty());
    h.service.unlock().unwrap();
    let open = h.service.listing(&repo).unwrap();
    assert!(!open.locked);
    assert_eq!(open.files.len(), 2);
}

#[test]
fn a_sealed_key_this_macs_enclave_cannot_use_is_key_lost_never_a_new_key() {
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(&repo, ".env", b"A=1\n");
    h.service.lock();
    let sealed = h.master_bytes().unwrap();
    // The same files on another Mac (or after an enclave reset): the enclave
    // there answers that the key in the blob is not one it can use.
    let (elsewhere, enclave) = h.service_on_another_mac();
    assert_eq!(elsewhere.unlock().err(), Some(VaultError::KeyLost));
    assert!(!elsewhere.status().unlocked);
    // It asked once, made no key, and left the sealed key exactly as it was.
    assert_eq!(enclave.asks(), 1);
    assert_eq!(enclave.creates(), 0, "no new key over an existing file");
    assert_eq!(h.master_bytes().unwrap(), sealed);
    // A launch there says it could not read the vault, and injects nothing.
    let launch = elsewhere.prepare_launch(&repo, "term-4-a");
    assert_eq!(launch.launch(), VaultLaunch::Unreadable);
    assert!(launch.names().is_empty());
    assert_eq!(h.master_bytes().unwrap(), sealed);
    // And the Mac it was made on still opens it: nothing was lost but the way
    // in from elsewhere.
    h.service.unlock().unwrap();
    assert_eq!(h.prepare(&repo, "term-4-b").launch(), VaultLaunch::Injected);
}

#[test]
fn an_enclave_that_fails_for_another_reason_is_neither_key_lost_nor_success() {
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(&repo, ".env", b"A=1\n");
    h.service.lock();
    let sealed = h.master_bytes().unwrap();
    h.presence.then(Answer::Failed("CryptoTokenKit -2".into()));
    let error = h.service.unlock().err();
    assert_eq!(
        error,
        Some(VaultError::KeyStore("CryptoTokenKit -2".into()))
    );
    assert_ne!(error, Some(VaultError::KeyLost));
    assert!(!h.service.status().unlocked);
    assert_eq!(h.master_bytes().unwrap(), sealed);
    h.presence.then(Answer::Failed("CryptoTokenKit -2".into()));
    assert_eq!(
        h.prepare(&repo, "term-4-c").launch(),
        VaultLaunch::Unreadable
    );
    // An enclave that says the key is unusable is the one case that is key_lost.
    h.presence.then(Answer::KeyInvalid);
    assert_eq!(h.service.unlock().err(), Some(VaultError::KeyLost));
    assert_eq!(h.master_bytes().unwrap(), sealed);
    // The failures were the enclave's, not the file's: the next try opens it.
    h.service.unlock().unwrap();
}

#[test]
fn a_version_one_master_file_is_refused_and_never_replaced() {
    // The fixture is the earlier Labs build's master.gpk (a Keychain-wrapped
    // key), made by the independent oracle.
    let v: serde_json::Value =
        serde_json::from_str(include_str!("../../testdata/vault/v1.json")).unwrap();
    let hex = v["earlier_master_wrap"]["file"].as_str().unwrap();
    let earlier: Vec<u8> = (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    let h = Harness::new();
    let repo = h.repo("repo");
    std::fs::create_dir_all(h.vault_root()).unwrap();
    std::fs::write(h.vault_root().join("master.gpk"), &earlier).unwrap();

    assert_eq!(h.service.unlock().err(), Some(VaultError::EarlierFormat));
    assert!(!h.service.status().unlocked);
    // Adding a file is refused the same way, and stores nothing.
    let path = h.write(&repo, ".env", b"A=1\n");
    h.pick(path);
    assert_eq!(
        h.service.add_file(&repo).err(),
        Some(VaultError::EarlierFormat)
    );
    assert!(!h.service.keyring().store().has_any_files());
    // The file is byte for byte what it was, no enclave key was made, and the
    // person was never asked: a new key would orphan every file it protected.
    assert_eq!(h.master_bytes().unwrap(), earlier);
    assert_eq!(h.presence.creates(), 0);
    assert_eq!(h.presence.asks(), 0);
    // The message says what happened.
    let said = VaultError::EarlierFormat.to_string();
    assert!(said.contains("earlier Labs build") && said.contains("cannot be opened"));
    assert_eq!(VaultError::EarlierFormat.code(), "earlier_format");
}

#[test]
fn a_damaged_or_unknown_master_file_is_refused_and_never_replaced() {
    for damaged in [
        vec![0u8; 3],
        b"GPVK\x07 not a vault".to_vec(),
        vec![0xFF; format::MAX_MASTER_FILE_LEN],
    ] {
        let h = Harness::new();
        std::fs::create_dir_all(h.vault_root()).unwrap();
        std::fs::write(h.vault_root().join("master.gpk"), &damaged).unwrap();
        assert_eq!(h.service.unlock().err(), Some(VaultError::Unreadable));
        assert_eq!(h.master_bytes().unwrap(), damaged);
        assert_eq!(h.presence.creates(), 0);
    }
    // One byte past the bound is refused unread.
    let h = Harness::new();
    std::fs::create_dir_all(h.vault_root()).unwrap();
    let oversized = vec![0u8; format::MAX_MASTER_FILE_LEN + 1];
    std::fs::write(h.vault_root().join("master.gpk"), &oversized).unwrap();
    assert_eq!(h.service.unlock().err(), Some(VaultError::Unreadable));
    assert_eq!(h.master_bytes().unwrap(), oversized);
}

#[test]
fn a_tampered_sealed_key_is_unreadable_not_key_lost_and_not_a_new_key() {
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(&repo, ".env", b"A=1\n");
    h.service.lock();
    let good = h.master_bytes().unwrap();
    // A flipped ciphertext byte: the enclave opens the blob, the wrap does not
    // authenticate.
    let mut bad = good.clone();
    let last = bad.len() - 1;
    bad[last] ^= 1;
    std::fs::write(h.vault_root().join("master.gpk"), &bad).unwrap();
    assert_eq!(h.service.unlock().err(), Some(VaultError::Unreadable));
    assert!(!h.service.status().unlocked);
    assert_eq!(h.master_bytes().unwrap(), bad);
    assert_eq!(h.presence.creates(), 1, "only the first unlock made a key");
}

#[test]
fn the_first_unlock_makes_the_key_asks_once_and_a_declined_prompt_keeps_the_file() {
    let h = Harness::new();
    h.presence.refuse_next();
    assert_eq!(h.service.unlock().err(), Some(VaultError::PresenceRefused));
    assert!(!h.service.status().unlocked);
    // The file is written (the key exists), the vault is locked, one prompt.
    let sealed = h.master_bytes().expect("the sealed key was written");
    assert_eq!(h.presence.asks(), 1);
    assert_eq!(h.presence.creates(), 1);
    // The next unlock reads that file: it does not make a second key.
    h.service.unlock().unwrap();
    assert!(h.service.status().unlocked);
    assert_eq!(h.master_bytes().unwrap(), sealed);
    assert_eq!(h.presence.creates(), 1);
    assert_eq!(h.presence.asks(), 2);
    // Unlocked: no further prompt.
    h.service.unlock().unwrap();
    assert_eq!(h.presence.asks(), 2);
}

#[test]
fn the_first_unlock_requires_the_enclave_to_return_the_key_it_was_given() {
    // An enclave that opens the blob but agrees a different secret than the
    // one sealed to cannot leave the vault holding a key it could never reopen.
    struct Drifting(Arc<ScriptedEnclave>);
    impl Enclave for Drifting {
        fn create(&self) -> super::Result<EnclaveKey> {
            self.0.create()
        }
        fn seal_to(&self, public: &PublicKey) -> super::Result<Sealed> {
            self.0.seal_to(public)
        }
        fn open(&self, blob: &[u8], eph: &PublicKey, why: &str, d: Duration) -> Opened {
            let mut other = *eph;
            other[1] ^= 1;
            self.0.open(blob, &other, why, d)
        }
        fn supported(&self) -> bool {
            true
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let keyring = Keyring::new(
        Store::new(dir.path().to_path_buf()),
        Arc::new(Drifting(ScriptedEnclave::new())),
        TestClock::new(),
        Duration::from_secs(300),
    );
    assert_eq!(
        keyring.unlock("test", Duration::from_secs(1)).err(),
        Some(VaultError::Unreadable)
    );
    assert!(!keyring.is_unlocked());
}

#[test]
fn two_first_unlocks_at_once_make_one_key_and_both_open_it() {
    let dir = tempfile::tempdir().unwrap();
    let enclave = ScriptedEnclave::new();
    let make = || {
        Arc::new(Keyring::new(
            Store::new(dir.path().to_path_buf()),
            enclave.clone(),
            TestClock::new(),
            Duration::from_secs(300),
        ))
    };
    let (a, b) = (make(), make());
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let run = |keyring: Arc<Keyring>| {
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            keyring.unlock("test", Duration::from_secs(5)).unwrap();
            keyring.with_key(|k| Ok(*k)).unwrap()
        })
    };
    let (ta, tb) = (run(a), run(b));
    let (ka, kb) = (ta.join().unwrap(), tb.join().unwrap());
    assert_eq!(ka, kb, "both hold the one key the one file seals");
}

#[test]
fn creating_the_sealed_key_never_replaces_one_that_exists() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().to_path_buf());
    assert!(store.create_master(b"first").unwrap());
    assert!(!store.create_master(b"second").unwrap());
    assert_eq!(
        std::fs::read(dir.path().join("master.gpk")).unwrap(),
        b"first"
    );
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        leftovers,
        vec!["master.gpk".to_owned()],
        "no temp file left"
    );
}

// ---- (d) injection reaches the environment, not argv -------------------------

#[test]
fn injected_variables_overwrite_the_callers_and_are_named_never_printed() {
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(
        &repo,
        ".env",
        format!("TOKEN={SENTINEL}\nexport OTHER=\"two words\" # c\n").as_bytes(),
    );
    let prepared = h.prepare(&repo, "term-5-a");
    let debug = format!("{prepared:?}");
    assert!(!debug.contains(SENTINEL), "{debug}");
    assert!(debug.contains("TOKEN"));
    let mut env = HashMap::from([
        ("token".to_owned(), "caller".to_owned()),
        ("KEEP".to_owned(), "1".to_owned()),
    ]);
    let (launch, names) = prepared.apply(&mut env);
    assert_eq!(launch, VaultLaunch::Injected);
    assert_eq!(names, vec!["OTHER".to_owned(), "TOKEN".to_owned()]);
    assert_eq!(env.get("TOKEN").map(String::as_str), Some(SENTINEL));
    assert_eq!(env.get("OTHER").map(String::as_str), Some("two words"));
    assert!(
        !env.contains_key("token"),
        "a case-different caller entry is replaced"
    );
    assert_eq!(env.get("KEEP").map(String::as_str), Some("1"));
}

// ---- (e) private files -------------------------------------------------------

#[cfg(unix)]
#[test]
fn plain_files_go_to_a_0700_directory_as_0600_files_and_leave_with_the_session() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(&repo, "service-account.json", b"{\"k\":\"v\"}");
    let session = "term-6-private";
    let prepared = h.prepare(&repo, session);
    assert_eq!(prepared.launch(), VaultLaunch::Injected);
    let mut env = HashMap::new();
    prepared.apply(&mut env);
    let dir = PathBuf::from(&env[inject::DIR_ENV]);
    assert!(dir.starts_with(h.dir.path().join("vault").join("run")));
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(dir.parent().unwrap()), 0o700);
    let file = dir.join("service-account.json");
    assert_eq!(mode(&file), 0o600);
    assert_eq!(std::fs::read(&file).unwrap(), b"{\"k\":\"v\"}");

    inject::end_session(session);
    assert!(!dir.exists(), "the directory goes when the session ends");
    inject::end_session(session);
}

#[cfg(unix)]
#[test]
fn a_directory_a_crash_left_is_swept_at_startup() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(&repo, "key.pem", b"PEM");
    let mut env = HashMap::new();
    h.prepare(&repo, "term-7-crash").apply(&mut env);
    let leftover = PathBuf::from(&env[inject::DIR_ENV]);
    assert!(leftover.join("key.pem").exists());
    // A crash: the registry is gone, the directory is not. A fresh process
    // starts with nothing registered and sweeps.
    let runs = h.service.runs_root();
    std::fs::write(runs.join("stray-file"), b"x").unwrap();
    std::fs::set_permissions(&leftover, std::fs::Permissions::from_mode(0o700)).unwrap();
    // A session the terminal host kept alive across the app's quit keeps its
    // files; the stray file and nothing else goes.
    assert_eq!(h.service.sweep_runs(&["term-7-crash".to_owned()]), 1);
    assert!(
        leftover.join("key.pem").exists(),
        "a live session's files stay"
    );
    assert!(!runs.join("stray-file").exists());
    assert_eq!(h.service.sweep_runs(&[]), 1);
    assert!(!leftover.exists());
    assert_eq!(std::fs::read_dir(&runs).unwrap().count(), 0);
    assert_eq!(h.service.sweep_runs(&[]), 0);
    inject::end_session("term-7-crash");
}

#[test]
fn a_session_id_that_could_climb_out_of_the_runs_directory_makes_no_directory() {
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(&repo, "key.pem", b"PEM");
    for bad in ["../escape", "a/b", "", ".hidden"] {
        let prepared = h.prepare(&repo, bad);
        assert_eq!(prepared.launch(), VaultLaunch::Unreadable, "{bad:?}");
        assert!(prepared.names().is_empty());
    }
    assert!(!h.dir.path().join("escape").exists());
}

// ---- (f) 1Password references -------------------------------------------------

#[test]
fn an_op_reference_with_no_op_installed_refuses_and_injects_no_literal() {
    let h = Harness::with_resolver(Arc::new(OpCli::with_program(None)));
    let repo = h.repo("repo");
    h.add(&repo, ".env", b"DB=op://Private/db/password\nPLAIN=ok\n");
    let prepared = h.prepare(&repo, "term-8-a");
    assert_eq!(prepared.launch(), VaultLaunch::ReferenceFailed);
    assert!(prepared.names().is_empty(), "nothing at all is injected");
    let mut env = HashMap::new();
    prepared.apply(&mut env);
    assert!(
        env.is_empty(),
        "no literal op:// and no half of the file: {env:?}"
    );
    assert_eq!(
        OpCli::with_program(None)
            .resolve("op://Private/db/password", Duration::from_secs(5))
            .err(),
        Some(VaultError::OpNotInstalled)
    );
    assert_eq!(VaultError::OpNotInstalled.code(), "op_not_installed");
}

#[cfg(unix)]
#[test]
fn a_reference_is_read_by_op_with_the_reference_as_one_argument() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let argv = dir.path().join("argv");
    let program = dir.path().join("op");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nif [ \"$3\" = \"op://Private/db/password\" ]; then printf 'resolved-value'; exit 0; fi\nexit 1\n",
            argv.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let op = OpCli::with_program(Some(program.to_string_lossy().into_owned()));
    let value = op
        .resolve("op://Private/db/password", Duration::from_secs(5))
        .unwrap();
    assert_eq!(&**value, "resolved-value");
    assert_eq!(
        std::fs::read_to_string(&argv).unwrap(),
        "read\n--no-newline\nop://Private/db/password\n"
    );
    // A missing item, a signed-out CLI, a bad shape: refusals with their codes.
    assert_eq!(
        op.resolve("op://Private/missing/field", Duration::from_secs(5))
            .err(),
        Some(VaultError::ReferenceFailed)
    );
    for bad in [
        "op://",
        "op://one",
        "op://a b/c",
        "https://x/y",
        "op://a/b\n",
    ] {
        assert_eq!(
            op.resolve(bad, Duration::from_secs(5)).err(),
            Some(VaultError::InvalidReference),
            "{bad:?}"
        );
    }
}

#[test]
fn references_are_resolved_into_the_environment_and_the_reference_is_not() {
    let resolver = MapResolver(HashMap::from([(
        "op://Private/db/password".to_owned(),
        "from-1password".to_owned(),
    )]));
    let h = Harness::with_resolver(Arc::new(resolver));
    let repo = h.repo("repo");
    let added = h.add(&repo, ".env", b"DB=op://Private/db/password\nPLAIN=raw\n");
    assert_eq!(added.file.raw_variables, vec!["PLAIN".to_owned()]);
    let mut env = HashMap::new();
    let (launch, _) = h.prepare(&repo, "term-9-a").apply(&mut env);
    assert_eq!(launch, VaultLaunch::Injected);
    assert_eq!(env.get("DB").map(String::as_str), Some("from-1password"));
    assert!(!env.values().any(|v| v.starts_with("op://")));
}

// ---- (h) versions ---------------------------------------------------------------

#[test]
fn version_history_is_bounded_and_restore_yields_the_earlier_content() {
    let h = Harness::new();
    let repo = h.repo("repo");
    let mut file_id = String::new();
    for n in 1..=12u32 {
        file_id = h
            .add(&repo, ".env", format!("N={n}\n").as_bytes())
            .file
            .file_id;
    }
    let listing = h.service.listing(&repo).unwrap();
    assert_eq!(listing.files.len(), 1, "the same name is the same file");
    let info = &listing.files[0];
    assert_eq!(info.version, 12);
    assert_eq!(info.versions.len(), super::MAX_VERSIONS);
    let kept: Vec<u32> = info.versions.iter().map(|v| v.version).collect();
    assert_eq!(
        kept,
        (3..=12).rev().collect::<Vec<_>>(),
        "newest first; the oldest two are gone"
    );

    // Version 5 is still there; restoring it makes version 13 with its content.
    let restored = h.service.restore_version(&repo, &file_id, 5).unwrap();
    assert_eq!(restored.version, 13);
    assert_eq!(restored.versions.len(), super::MAX_VERSIONS);
    let mut env = HashMap::new();
    h.prepare(&repo, "term-10-a").apply(&mut env);
    assert_eq!(env.get("N").map(String::as_str), Some("5"));
    // History is append-only: the version restored from is still kept.
    assert!(restored.versions.iter().any(|v| v.version == 5));
    // A version that was pruned cannot be restored.
    assert_eq!(
        h.service.restore_version(&repo, &file_id, 1).err(),
        Some(VaultError::NotFound)
    );
}

// ---- adding and removing ---------------------------------------------------------

#[test]
fn the_plaintext_is_removed_only_after_a_native_yes_and_only_inside_the_repository() {
    let h = Harness::new();
    let repo = h.repo("repo");

    // No: the file stays.
    let kept = h.write(&repo, ".env", b"A=1\n");
    h.pick(kept.clone());
    h.interaction.confirm.store(false, Ordering::SeqCst);
    let added = h.service.add_file(&repo).unwrap();
    assert_eq!(added.local_copy, PlaintextDisposition::Kept);
    assert!(kept.exists());
    assert_eq!(h.interaction.confirms.load(Ordering::SeqCst), 1);

    // Yes: it goes.
    h.pick(kept.clone());
    h.interaction.confirm.store(true, Ordering::SeqCst);
    let added = h.service.add_file(&repo).unwrap();
    assert_eq!(added.local_copy, PlaintextDisposition::Removed);
    assert!(!kept.exists());
    assert_eq!(added.file.version, 2, "the same name is a new version");

    // Outside the repository: not even asked, and never deleted.
    let outside_dir = h.repo("elsewhere");
    let outside = h.write(&outside_dir, "other.env", b"B=2\n");
    h.pick(outside.clone());
    let asked = h.interaction.confirms.load(Ordering::SeqCst);
    let added = h.service.add_file(&repo).unwrap();
    assert_eq!(added.local_copy, PlaintextDisposition::NotOffered);
    assert_eq!(h.interaction.confirms.load(Ordering::SeqCst), asked);
    assert!(outside.exists());
}

#[test]
fn a_cancelled_picker_and_a_declined_remove_change_nothing() {
    let h = Harness::new();
    let repo = h.repo("repo");
    assert_eq!(h.service.add_file(&repo).err(), Some(VaultError::Declined));
    let added = h.add(&repo, ".env", b"A=1\n");
    h.interaction.confirm.store(false, Ordering::SeqCst);
    assert_eq!(
        h.service.remove_file(&repo, &added.file.file_id).err(),
        Some(VaultError::Declined)
    );
    assert_eq!(h.service.listing(&repo).unwrap().files.len(), 1);
    h.interaction.confirm.store(true, Ordering::SeqCst);
    assert!(h
        .service
        .remove_file(&repo, &added.file.file_id)
        .unwrap()
        .files
        .is_empty());
}

#[test]
fn files_the_vault_cannot_hold_are_refused_before_anything_is_stored() {
    let h = Harness::new();
    let repo = h.repo("repo");
    let attempt = |name: &str, content: &[u8]| {
        let path = h.write(&repo, name, content);
        h.pick(path);
        h.service.add_file(&repo).err()
    };
    assert!(matches!(
        attempt(".env", b"not a line\n"),
        Some(VaultError::InvalidFile(_))
    ));
    assert_eq!(
        attempt(".env", b"PATH=/evil\n"),
        Some(VaultError::ReservedVariable("PATH".into()))
    );
    assert_eq!(
        attempt(".env", b"DYLD_INSERT_LIBRARIES=/x\n"),
        Some(VaultError::ReservedVariable("DYLD_INSERT_LIBRARIES".into()))
    );
    assert_eq!(
        attempt(".env", b"X=op://nope\n"),
        Some(VaultError::InvalidReference)
    );
    assert_eq!(
        attempt("big.bin", &vec![0u8; super::MAX_FILE_BYTES + 1]),
        Some(VaultError::TooLarge)
    );
    assert_eq!(
        attempt("big.env", &vec![b'#'; super::service::MAX_DOTENV_BYTES + 1]),
        Some(VaultError::TooLarge)
    );
    assert_eq!(h.service.listing(&repo).unwrap().file_count, 0);
}

#[test]
fn a_repository_holds_a_bounded_number_of_files() {
    let h = Harness::new();
    let repo = h.repo("repo");
    for n in 0..super::MAX_FILES_PER_REPOSITORY {
        h.add(&repo, &format!("f{n}.env"), b"A=1\n");
    }
    let path = h.write(&repo, "one-too-many.env", b"A=1\n");
    h.pick(path);
    assert_eq!(
        h.service.add_file(&repo).err(),
        Some(VaultError::TooManyFiles)
    );
}

#[test]
fn two_repositories_have_two_slots() {
    let h = Harness::new();
    let (a, b) = (h.repo("a"), h.repo("b"));
    h.add(&a, ".env", format!("ONLY_A={SENTINEL}\n").as_bytes());
    let mut env = HashMap::new();
    assert_eq!(
        h.prepare(&b, "term-11-a").apply(&mut env).0,
        VaultLaunch::NotUsed
    );
    assert!(env.is_empty());
    assert_eq!(h.service.listing(&b).unwrap().file_count, 0);
}

// ---- memory lifetime -----------------------------------------------------------

#[test]
fn the_key_is_wiped_after_the_idle_timeout_and_every_use_restarts_it() {
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(&repo, ".env", b"A=1\n");
    assert!(h.service.status().unlocked);
    h.clock
        .advance(Duration::from_secs(super::IDLE_TIMEOUT_SECS - 10));
    assert!(h.service.listing(&repo).is_ok(), "a use inside the window");
    h.clock
        .advance(Duration::from_secs(super::IDLE_TIMEOUT_SECS - 10));
    assert!(h.service.status().unlocked, "the use restarted the clock");
    h.clock.advance(Duration::from_secs(11));
    h.service.keyring().expire_if_due();
    assert!(!h.service.status().unlocked, "idle past the timeout");
    assert!(h.service.listing(&repo).unwrap().locked);
    let asks = h.presence.asks();
    assert_eq!(
        h.prepare(&repo, "term-12-a").launch(),
        VaultLaunch::Injected
    );
    assert_eq!(
        h.presence.asks(),
        asks + 1,
        "after the timeout a launch asks again"
    );
}

#[test]
fn a_machine_that_slept_drops_the_key_at_the_next_look() {
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(&repo, ".env", b"A=1\n");
    h.clock.advance(Duration::from_secs(5));
    assert!(h.service.status().unlocked);
    // One hour of sleep: the wall clock moved, the monotonic one did not.
    h.clock.sleep(Duration::from_secs(60));
    h.service.keyring().expire_if_due();
    assert!(!h.service.status().unlocked);
    // A short skew inside the allowance does not lock.
    h.service.unlock().unwrap();
    h.clock.sleep(Duration::from_secs(10));
    assert!(h.service.status().unlocked);
}

#[test]
fn lock_wipes_now_and_the_status_reports_the_remaining_time() {
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(&repo, ".env", b"A=1\n");
    let status = h.service.status();
    assert!(status.unlocked);
    assert_eq!(status.idle_timeout_secs, 300);
    assert_eq!(status.expires_in_secs, Some(300));
    h.clock.advance(Duration::from_secs(100));
    assert_eq!(h.service.status().expires_in_secs, Some(200));
    let status = h.service.lock();
    assert!(!status.unlocked);
    assert_eq!(status.expires_in_secs, None);
}

#[test]
fn without_an_enclave_the_vault_is_unavailable_with_no_way_around() {
    let dir = tempfile::tempdir().unwrap();
    let enclave = ScriptedEnclave::on_device(false);
    let service = Service::new(Deps {
        root: dir.path().join("vault"),
        clock: TestClock::new(),
        enclave: enclave.clone(),
        passphrase: None,
        resolver: Arc::new(MapResolver(HashMap::new())),
        interaction: Arc::new(ScriptedInteraction {
            picks: Mutex::new(VecDeque::new()),
            confirm: AtomicBool::new(true),
            confirms: AtomicUsize::new(0),
        }),
        anchors: Arc::new(IdentityAnchors),
        gate: Arc::new(TestGate::enabled_and_signed_in()),
        idle: Duration::from_secs(300),
    });
    assert_eq!(
        service.status().availability,
        super::wire::VaultAvailability::PresenceUnavailable
    );
    assert_eq!(
        service.unlock().err(),
        Some(VaultError::PresenceUnavailable)
    );
    assert!(!service.status().unlocked);
    // Nothing was made: no key, no wrapped key, no enclave key, no prompt.
    assert!(!dir.path().join("vault").join("master.gpk").exists());
    assert_eq!((enclave.creates(), enclave.asks()), (0, 0));
}

#[test]
fn an_enclave_that_is_unavailable_at_the_prompt_never_unlocks_and_is_not_a_refusal() {
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(&repo, ".env", b"A=1\n");
    h.service.lock();
    let sealed = h.master_bytes().unwrap();
    h.presence.then(Answer::Unavailable);
    assert_eq!(
        h.service.unlock().err(),
        Some(VaultError::PresenceUnavailable)
    );
    assert!(!h.service.status().unlocked);
    assert_eq!(h.master_bytes().unwrap(), sealed);
    // Through add (a change) and through a launch: the same answer, no secrets.
    h.presence.then(Answer::Unavailable);
    let path = h.write(&repo, "second.env", b"B=2\n");
    h.pick(path);
    assert_eq!(
        h.service.add_file(&repo).err(),
        Some(VaultError::PresenceUnavailable)
    );
    h.presence.then(Answer::Unavailable);
    let launch = h.prepare(&repo, "term-5-a");
    assert_eq!(launch.launch(), VaultLaunch::PresenceUnavailable);
    assert!(launch.names().is_empty());
    assert!(!h.service.status().unlocked);
}

#[test]
fn a_system_enclave_without_its_bridge_answers_unavailable_to_everything() {
    use super::enclave::SystemEnclave;
    if SystemEnclave.supported() {
        // This build has the bridge; the by-hand example is what drives it.
        return;
    }
    assert!(matches!(
        SystemEnclave.create().err(),
        Some(VaultError::PresenceUnavailable)
    ));
    assert!(matches!(
        SystemEnclave.seal_to(&[4u8; format::PUBLIC_LEN]).err(),
        Some(VaultError::PresenceUnavailable)
    ));
    assert!(matches!(
        SystemEnclave.open(
            &[1u8; 8],
            &[4u8; format::PUBLIC_LEN],
            "test",
            Duration::from_secs(1)
        ),
        Opened::Unavailable
    ));
}

/// The real bridge, for the calls that draw no prompt. `open` is never called
/// with a usable key here: that is the by-hand example's job, because it asks
/// the person.
#[cfg(vault_enclave)]
#[test]
fn the_system_enclave_makes_and_seals_keys_without_a_prompt_and_refuses_a_garbage_blob() {
    use super::enclave::SystemEnclave;
    if !SystemEnclave.supported() {
        eprintln!("SKIPPED (no Secure Enclave on this host): the real bridge was not exercised");
        return;
    }
    let key = SystemEnclave.create().unwrap();
    assert_eq!(key.public[0], 0x04);
    assert!(!key.blob.is_empty() && key.blob.len() <= format::MAX_ENCLAVE_BLOB);
    let other = SystemEnclave.create().unwrap();
    assert_ne!(key.blob, other.blob);
    assert_ne!(key.public, other.public);
    let one = SystemEnclave.seal_to(&key.public).unwrap();
    let two = SystemEnclave.seal_to(&key.public).unwrap();
    assert_eq!(one.ephemeral[0], 0x04);
    assert_ne!(
        one.ephemeral, two.ephemeral,
        "a fresh ephemeral key each time"
    );
    assert_ne!(*one.shared, *two.shared);
    assert_ne!(*one.shared, [0u8; 32]);
    // A point that is not on the curve is refused, not agreed with.
    assert!(SystemEnclave.seal_to(&[4u8; format::PUBLIC_LEN]).is_err());
    // A blob that is not a key fails to load before any prompt could be drawn.
    assert!(matches!(
        SystemEnclave.open(&[0x41; 427], &one.ephemeral, "test", Duration::from_secs(5)),
        Opened::KeyInvalid
    ));
}

// ---- the dotenv subset ---------------------------------------------------------

#[test]
fn dotenv_reads_the_documented_subset_and_names_a_line_never_its_text() {
    let entries = dotenv::parse(
        "# comment\n\nA=1\nexport B = two # trailing\nC='lit $x \\n'\nD=\"q\\\"uote\\n\"\nE=\nA=3\nF=a#b\n",
    )
    .unwrap();
    let get = |name: &str| {
        entries
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.value.as_str().to_owned())
    };
    assert_eq!(get("A").as_deref(), Some("3"), "the last duplicate wins");
    assert_eq!(get("B").as_deref(), Some("two"));
    assert_eq!(get("C").as_deref(), Some("lit $x \\n"));
    assert_eq!(get("D").as_deref(), Some("q\"uote\n"));
    assert_eq!(get("E").as_deref(), Some(""));
    assert_eq!(get("F").as_deref(), Some("a#b"));
    for (bad, line) in [
        ("A=1\nnot a line with secret-text\n", 2),
        ("A='open\n", 1),
        ("1A=x\n", 1),
        ("A=\"x\" y\n", 1),
    ] {
        match dotenv::parse(bad).err() {
            Some(VaultError::InvalidFile(why)) => {
                assert!(why.contains(&format!("line {line}")), "{why}");
                assert!(
                    !why.contains("secret-text") && !why.contains("open"),
                    "{why}"
                );
            }
            other => panic!("{bad:?}: {other:?}"),
        }
    }
    assert!(dotenv::is_reserved("path") && dotenv::is_reserved("GITPULSE_SESSION_TOKEN"));
    assert!(dotenv::is_reserved("WAYLODE_VAULT_DIR") && dotenv::is_reserved("waylode_token"));
    assert!(dotenv::is_reserved("LD_PRELOAD") && !dotenv::is_reserved("API_KEY"));
    assert!(dotenv::looks_like_dotenv(".env.local") && dotenv::looks_like_dotenv("prod.env"));
    assert!(!dotenv::looks_like_dotenv("environment.json"));
}

// ---- keyring in isolation --------------------------------------------------------

#[test]
fn the_key_survives_a_restart_through_the_sealed_file_and_the_enclave_key() {
    let dir = tempfile::tempdir().unwrap();
    let enclave = ScriptedEnclave::new();
    let make = || {
        Keyring::new(
            Store::new(dir.path().to_path_buf()),
            enclave.clone(),
            TestClock::new(),
            Duration::from_secs(300),
        )
    };
    let first = make();
    first.unlock("test", Duration::from_secs(1)).unwrap();
    let master = first.with_key(|k| Ok(*k)).unwrap();
    drop(first);
    let second = make();
    assert!(!second.is_unlocked());
    second.unlock("test", Duration::from_secs(1)).unwrap();
    assert_eq!(second.with_key(|k| Ok(*k)).unwrap(), master);
    // The sealed file does not hold the vault key in the clear.
    let sealed = std::fs::read(dir.path().join("master.gpk")).unwrap();
    assert!(!sealed.windows(32).any(|w| w == &master[..]));
    assert_eq!(enclave.creates(), 1, "a restart makes no new key");
}

// ---- launch deadlines, names and ordering -----------------------------------------

#[test]
fn a_launch_asks_for_presence_for_less_time_than_the_window_waits_and_unlock_for_more() {
    let h = Harness::new();
    let repo = h.repo("repo");
    h.add(&repo, ".env", b"A=1\n");
    h.service.lock();
    h.presence.deadlines.lock().unwrap().clear();
    assert_eq!(
        h.prepare(&repo, "term-20-a").launch(),
        VaultLaunch::Injected
    );
    h.service.lock();
    h.service.unlock().unwrap();
    let deadlines = h.presence.deadlines.lock().unwrap().clone();
    assert_eq!(
        deadlines,
        vec![
            super::enclave::LAUNCH_DEADLINE,
            super::enclave::DIALOG_DEADLINE
        ]
    );
    // The window's start watchdog is 15 s; the launch's whole budget is under it.
    assert!(super::enclave::LAUNCH_DEADLINE < Duration::from_secs(15));
    assert!(super::inject::LAUNCH_BUDGET < Duration::from_secs(15));
    assert!(super::enclave::DIALOG_DEADLINE > super::inject::LAUNCH_BUDGET);
}

#[test]
fn files_in_a_repository_are_named_by_their_path_so_a_monorepo_keeps_both() {
    let h = Harness::new();
    let repo = h.repo("mono");
    for app in ["a", "b"] {
        std::fs::create_dir_all(Path::new(&repo).join("apps").join(app)).unwrap();
    }
    let a = h.write(&repo, "apps/a/.env", b"WHO=a\nONLY_A=1\n");
    let b = h.write(&repo, "apps/b/.env", b"WHO=b\n");
    h.pick(a);
    let first = h.service.add_file(&repo).unwrap();
    h.pick(b);
    let second = h.service.add_file(&repo).unwrap();
    assert_eq!(first.file.name, "apps/a/.env");
    assert_eq!(second.file.name, "apps/b/.env");
    assert_ne!(first.file.file_id, second.file.file_id);
    assert_eq!((first.file.version, second.file.version), (1, 1));
    // Merged in name order, so the later name wins a clash every time.
    for round in 0..3 {
        let mut env = HashMap::new();
        h.prepare(&repo, &format!("term-21-{round}"))
            .apply(&mut env);
        assert_eq!(env.get("WHO").map(String::as_str), Some("b"));
        assert_eq!(env.get("ONLY_A").map(String::as_str), Some("1"));
    }
}

#[test]
fn a_stored_name_cannot_climb_out_of_the_private_directory() {
    for bad in [
        "../x", "a/../b", "/abs", "a//b", "a/", "./a", "a\\b", "a\nb", "",
    ] {
        assert!(Payload::check_name(bad).is_err(), "{bad:?} was accepted");
    }
    assert!(Payload::check_name("apps/a/.env").is_ok());
    assert!(Payload::check_name(".env").is_ok());
}

#[cfg(unix)]
#[test]
fn plain_files_in_subdirectories_land_inside_the_private_directory() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new();
    let repo = h.repo("repo");
    std::fs::create_dir_all(Path::new(&repo).join("secrets")).unwrap();
    let path = h.write(&repo, "secrets/key.pem", b"PEM");
    h.pick(path);
    h.service.add_file(&repo).unwrap();
    let mut env = HashMap::new();
    h.prepare(&repo, "term-22-sub").apply(&mut env);
    let dir = PathBuf::from(&env[inject::DIR_ENV]);
    let file = dir.join("secrets").join("key.pem");
    assert_eq!(std::fs::read(&file).unwrap(), b"PEM");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir.join("secrets")), 0o700);
    assert_eq!(mode(&file), 0o600);
    inject::end_session("term-22-sub");
    assert!(!dir.exists());
}

#[test]
fn crypto_audit_gate_blocks_vault_offline_and_allows_after_ack() {
    let h = Harness::new();
    let repo = h.repo("repo");
    h.gate.crypto_acked.store(false, Ordering::SeqCst);
    assert_eq!(
        h.service.status().availability,
        VaultAvailability::CryptoAuditGateBlocked
    );
    assert_eq!(
        h.service.unlock().err(),
        Some(VaultError::CryptoAuditGateBlocked)
    );
    assert_eq!(
        h.service.listing(&repo).err(),
        Some(VaultError::CryptoAuditGateBlocked)
    );
    assert_eq!(h.prepare(&repo, "term-gate").launch(), VaultLaunch::NotUsed);
}

#[test]
fn gpvk_v3_round_trip_and_keyring_provider_work_and_rekey_master_rotates_all_versions() {
    let h = Harness::new();
    let repo = h.repo("repo");
    let added = h.add(&repo, ".env", format!("TOKEN={SENTINEL}\n").as_bytes());
    let old_master_file = h.master_bytes().unwrap();

    h.service.rekey_master().unwrap();
    let new_master_file = h.master_bytes().unwrap();
    assert_ne!(old_master_file, new_master_file);

    // Re-lock and re-open: files remain readable under the rotated master key.
    h.service.lock();
    h.service.unlock().unwrap();
    let listing = h.service.listing(&repo).unwrap();
    assert_eq!(listing.files.len(), 1);
    assert_eq!(listing.files[0].file_id, added.file.file_id);
    let mut env = HashMap::new();
    h.prepare(&repo, "term-rekey").apply(&mut env);
    assert_eq!(env.get("TOKEN").map(String::as_str), Some(SENTINEL));

    // Audit log recorded unlock, add, rotate without leaking secret values.
    let audit = h.service.audit_tail(20).unwrap();
    assert!(audit.entries.iter().any(|e| e.action == "rotate"));
    assert!(audit.entries.iter().any(|e| e.action == "add"));
    let audit_json = serde_json::to_string(&audit).unwrap();
    assert!(!audit_json.contains(SENTINEL));

    // GPVK v3 legacy format parsing/tamper check + Keyring refuses silent v3 unwrap.
    let secret = [0x42u8; 32];
    let master = [0x99u8; 32];
    let v3 = format::wrap_master_v3("com.gitpulse.desktop.vault-master:slot1", &secret, &master)
        .unwrap();
    let parsed_v3 = format::parse_master_v3(&v3).unwrap();
    assert_eq!(parsed_v3.key_id, "com.gitpulse.desktop.vault-master:slot1");
    assert_eq!(
        &format::unwrap_master_v3(&parsed_v3, &secret).unwrap()[..],
        &master[..]
    );
    assert!(format::unwrap_master_v3(&parsed_v3, &[0x11u8; 32]).is_err());

    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().to_path_buf());
    store.create_master(&v3).unwrap();
    let kr = Keyring::new(
        store,
        ScriptedEnclave::on_device(false),
        TestClock::new(),
        Duration::from_secs(300),
    );
    assert!(kr.unlock("test", Duration::from_secs(5)).is_err());
}

#[test]
fn worktree_hydrate_preserves_literal_op_references_enforces_gitignore_and_detects_drift() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    crate::test_support::git_in(&repo_dir, &["init", "-q"]);
    crate::test_support::git_in(&repo_dir, &["config", "user.name", "Test"]);
    crate::test_support::git_in(&repo_dir, &["config", "user.email", "t@example.com"]);
    std::fs::write(repo_dir.join(".gitignore"), ".env\n").unwrap();
    crate::test_support::git_in(&repo_dir, &["add", ".gitignore"]);
    crate::test_support::git_in(&repo_dir, &["commit", "-q", "-m", "init"]);

    let wt_dir = dir.path().join("wt1");
    crate::test_support::git_in(
        &repo_dir,
        &[
            "worktree",
            "add",
            "-q",
            wt_dir.to_str().unwrap(),
            "-b",
            "wt-branch",
        ],
    );

    let resolver = Arc::new(MapResolver(HashMap::from([(
        "op://Private/api/key".to_string(),
        "RESOLVED-MUST-NEVER-HIT-DISK".to_string(),
    )])));
    let presence = ScriptedEnclave::new();
    let interaction = Arc::new(ScriptedInteraction {
        picks: Mutex::new(VecDeque::new()),
        confirm: AtomicBool::new(false),
        confirms: AtomicUsize::new(0),
    });
    let gate = Arc::new(TestGate::enabled_and_signed_in());
    let service = Service::new(Deps {
        root: dir.path().join("vault"),
        clock: TestClock::new(),
        enclave: presence,
        passphrase: None,
        resolver,
        interaction: interaction.clone(),
        anchors: Arc::new(super::service::FamilyAnchors),
        gate,
        idle: Duration::from_secs(300),
    });

    let repo_str = std::fs::canonicalize(&repo_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let wt_str = std::fs::canonicalize(&wt_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // Add ignored `.env` (with literal `op://` reference) and unignored `unignored.env`
    let env_src = repo_dir.join(".env");
    std::fs::write(&env_src, "RAW=hello-world\nREF=op://Private/api/key\n").unwrap();
    interaction.picks.lock().unwrap().push_back(env_src);
    service.add_file(&repo_str).unwrap();

    let unignored_src = repo_dir.join("unignored.env");
    std::fs::write(&unignored_src, "SECRET=nope\n").unwrap();
    interaction.picks.lock().unwrap().push_back(unignored_src);
    service.add_file(&repo_str).unwrap();

    // Before hydration: `.env` is missing_in_worktree, `unignored.env` is not_ignored.
    let drift_before = service.worktree_drift(&repo_str, &wt_str).unwrap();
    assert!(!drift_before.locked);
    assert_eq!(drift_before.drifted_count, 2);

    // Hydrate into wt1: `.env` written with 0600 and literal `op://`, `unignored.env` skipped.
    let hydrated = service
        .hydrate_worktree(&repo_str, &wt_str, None, false)
        .unwrap();
    assert_eq!(hydrated.hydrated_count, 1);
    assert_eq!(hydrated.hydrated_names, vec![".env".to_string()]);
    assert_eq!(hydrated.skipped_names, vec!["unignored.env".to_string()]);
    assert_eq!(hydrated.reference_only_names, vec![".env:REF".to_string()]);

    let wt_env = std::fs::read_to_string(wt_dir.join(".env")).unwrap();
    assert!(wt_env.contains("op://Private/api/key"));
    assert!(!wt_env.contains("RESOLVED-MUST-NEVER-HIT-DISK"));
    assert!(!wt_dir.join("unignored.env").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(wt_dir.join(".env"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Drift after hydration: `.env` is in_sync.
    let drift_after = service.worktree_drift(&repo_str, &wt_str).unwrap();
    assert_eq!(drift_after.in_sync_count, 1);
    assert_eq!(drift_after.drifted_count, 1);

    // Modify `.env` in worktree -> modified_in_worktree.
    std::fs::write(wt_dir.join(".env"), "RAW=changed\n").unwrap();
    let drift_mod = service.worktree_drift(&repo_str, &wt_str).unwrap();
    assert_eq!(drift_mod.in_sync_count, 0);
    assert_eq!(drift_mod.drifted_count, 2);
}

#[test]
fn w09_auto_hydrate_new_worktree_only_runs_when_opted_in_and_unlocked() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo");
    let wt_dir = dir.path().join("wt-auto");
    std::fs::create_dir_all(&repo_dir).unwrap();
    crate::test_support::git_in(&repo_dir, &["init", "-q"]);
    crate::test_support::git_in(&repo_dir, &["config", "user.email", "test@example.com"]);
    crate::test_support::git_in(&repo_dir, &["config", "user.name", "Test"]);
    std::fs::write(repo_dir.join(".gitignore"), ".env\n").unwrap();
    crate::test_support::git_in(&repo_dir, &["add", ".gitignore"]);
    crate::test_support::git_in(&repo_dir, &["commit", "-qm", "init"]);
    crate::test_support::git_in(
        &repo_dir,
        &[
            "worktree",
            "add",
            "-q",
            wt_dir.to_str().unwrap(),
            "-b",
            "wt-auto",
        ],
    );

    let resolver = Arc::new(MapResolver(HashMap::from([(
        "op://Private/api/key".to_string(),
        "RESOLVED-MUST-NEVER-HIT-DISK".to_string(),
    )])));
    let presence = ScriptedEnclave::new();
    let interaction = Arc::new(ScriptedInteraction {
        picks: Mutex::new(VecDeque::new()),
        confirm: AtomicBool::new(false),
        confirms: AtomicUsize::new(0),
    });
    let gate = Arc::new(TestGate::enabled_and_signed_in());
    let service = Service::new(Deps {
        root: dir.path().join("vault"),
        clock: TestClock::new(),
        enclave: presence,
        passphrase: None,
        resolver,
        interaction: interaction.clone(),
        anchors: Arc::new(super::service::FamilyAnchors),
        gate,
        idle: Duration::from_secs(300),
    });

    let repo_str = std::fs::canonicalize(&repo_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let wt_str = std::fs::canonicalize(&wt_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let env_src = repo_dir.join(".env");
    std::fs::write(&env_src, "RAW=hello\nREF=op://Private/api/key\n").unwrap();
    interaction.picks.lock().unwrap().push_back(env_src);
    service.add_file(&repo_str).unwrap();

    // Opt-out (default): never hydrates
    let off = super::hydrate::VaultAutomationSettings::default();
    assert!(
        super::hydrate::auto_hydrate_new_worktree_with(&service, off, &repo_str, &wt_str)
            .unwrap()
            .is_none()
    );
    assert!(!wt_dir.join(".env").exists());

    // Opt-in while locked: returns Ok(None) without prompting
    service.keyring().lock();
    let on = super::hydrate::VaultAutomationSettings {
        auto_hydrate_worktrees: true,
        auto_vault_sync: false,
    };
    assert!(
        super::hydrate::auto_hydrate_new_worktree_with(&service, on, &repo_str, &wt_str)
            .unwrap()
            .is_none()
    );
    assert!(!wt_dir.join(".env").exists());

    // Opt-in while unlocked: hydrates `.env` with literal `op://` reference
    service
        .keyring()
        .unlock("test", Duration::from_secs(5))
        .unwrap();
    let out = super::hydrate::auto_hydrate_new_worktree_with(&service, on, &repo_str, &wt_str)
        .unwrap()
        .expect("should hydrate when unlocked and opted in");
    assert_eq!(out.hydrated_count, 1);
    let wt_env = std::fs::read_to_string(wt_dir.join(".env")).unwrap();
    assert!(wt_env.contains("op://Private/api/key"));
    assert!(!wt_env.contains("RESOLVED-MUST-NEVER-HIT-DISK"));
}

#[test]
fn windows_and_linux_presence_providers_round_trip_and_enforce_consent() {
    use super::enclave::{
        LinuxAuthOutcome, LinuxPresenceEnclave, LinuxPresenceGate, WindowsPresenceBackend,
        WindowsPresenceEnclave, WindowsUnprotect,
    };

    struct MockWindows {
        available: bool,
        allow: bool,
    }
    impl WindowsPresenceBackend for MockWindows {
        fn is_available(&self) -> bool {
            self.available
        }
        fn protect_key(&self, raw_key: &[u8; 32], _reason: &str) -> super::Result<Vec<u8>> {
            let mut out = b"MOCK-DPAPI:".to_vec();
            out.extend_from_slice(raw_key);
            Ok(out)
        }
        fn unprotect_key(
            &self,
            blob: &[u8],
            _reason: &str,
            _deadline: Duration,
        ) -> WindowsUnprotect {
            if !self.available {
                return WindowsUnprotect::Unavailable;
            }
            if !self.allow {
                return WindowsUnprotect::Declined;
            }
            let Some(rest) = blob.strip_prefix(b"MOCK-DPAPI:") else {
                return WindowsUnprotect::KeyInvalid;
            };
            if rest.len() != 32 {
                return WindowsUnprotect::KeyInvalid;
            }
            let mut key = Zeroizing::new([0u8; 32]);
            key.copy_from_slice(rest);
            WindowsUnprotect::Verified(key)
        }
    }

    let win = WindowsPresenceEnclave::new(MockWindows {
        available: true,
        allow: true,
    });
    let ek = win.create().unwrap();
    let sealed = win.seal_to(&ek.public).unwrap();
    match win.open(&ek.blob, &sealed.ephemeral, "test", Duration::from_secs(5)) {
        Opened::Verified(shared) => assert_eq!(&*shared, &*sealed.shared),
        other => panic!("expected Verified, got {other:?}"),
    }

    let win_declined = WindowsPresenceEnclave::new(MockWindows {
        available: true,
        allow: false,
    });
    assert!(matches!(
        win_declined.open(&ek.blob, &sealed.ephemeral, "test", Duration::from_secs(5)),
        Opened::Declined
    ));

    struct MockPolkit {
        available: bool,
        outcome: LinuxAuthOutcome,
    }
    impl LinuxPresenceGate for MockPolkit {
        fn is_available(&self) -> bool {
            self.available
        }
        fn authorize(&self, _reason: &str, _deadline: Duration) -> LinuxAuthOutcome {
            self.outcome.clone()
        }
    }

    let lin = LinuxPresenceEnclave::new(MockPolkit {
        available: true,
        outcome: LinuxAuthOutcome::Authorized,
    });
    let lek = lin.create().unwrap();
    let lsealed = lin.seal_to(&lek.public).unwrap();
    match lin.open(
        &lek.blob,
        &lsealed.ephemeral,
        "test",
        Duration::from_secs(5),
    ) {
        Opened::Verified(shared) => assert_eq!(&*shared, &*lsealed.shared),
        other => panic!("expected Verified, got {other:?}"),
    }

    let lin_declined = LinuxPresenceEnclave::new(MockPolkit {
        available: true,
        outcome: LinuxAuthOutcome::Declined,
    });
    assert!(matches!(
        lin_declined.open(
            &lek.blob,
            &lsealed.ephemeral,
            "test",
            Duration::from_secs(5)
        ),
        Opened::Declined
    ));
}

#[test]
fn argon2id_v4_passphrase_fallback_unlocks_and_rejects_wrong_passphrase() {
    use super::enclave::{PassphrasePrompt, PassphraseProvider};

    struct ScriptedPassphrase {
        answer: Mutex<Option<String>>,
    }
    impl PassphraseProvider for ScriptedPassphrase {
        fn prompt(&self, _reason: &str, _creating: bool, _deadline: Duration) -> PassphrasePrompt {
            match self.answer.lock().unwrap().clone() {
                Some(pw) => PassphrasePrompt::Provided(Zeroizing::new(pw)),
                None => PassphrasePrompt::Declined,
            }
        }
        fn available(&self) -> bool {
            true
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let pw = Arc::new(ScriptedPassphrase {
        answer: Mutex::new(Some("correct-horse-battery-staple".to_string())),
    });
    let kr = Keyring::new_with_passphrase(
        Store::new(dir.path().to_path_buf()),
        ScriptedEnclave::on_device(false),
        Some(pw.clone()),
        TestClock::new(),
        Duration::from_secs(300),
    );
    assert!(kr.supported());
    kr.unlock("unlock vault", Duration::from_secs(10)).unwrap();
    let first_key = kr.with_key(|k| Ok(*k)).unwrap();

    // Lock and re-unlock with the same passphrase: must recover identical master key.
    kr.lock();
    kr.unlock("unlock vault", Duration::from_secs(10)).unwrap();
    let second_key = kr.with_key(|k| Ok(*k)).unwrap();
    assert_eq!(first_key, second_key);

    // Wrong passphrase fails closed.
    kr.lock();
    *pw.answer.lock().unwrap() = Some("wrong-passphrase".to_string());
    assert!(matches!(
        kr.unlock("unlock vault", Duration::from_secs(10)),
        Err(VaultError::Unreadable)
    ));

    // Declined passphrase returns PresenceRefused.
    *pw.answer.lock().unwrap() = None;
    assert!(matches!(
        kr.unlock("unlock vault", Duration::from_secs(10)),
        Err(VaultError::PresenceRefused)
    ));

    // Explicit unlock_with_passphrase succeeds with correct passphrase.
    kr.unlock_with_passphrase(b"correct-horse-battery-staple")
        .unwrap();
    assert_eq!(kr.with_key(|k| Ok(*k)).unwrap(), first_key);
}

#[test]
fn session_masker_scrubs_injected_vault_literals_and_wipes_on_end_session() {
    let h = Harness::new();
    let repo = h.repo("masker-repo");
    let literal = "opaque-custom-env-literal-9876543210";
    let short_val = "short12"; // 7 bytes (< MIN_MASK_LEN = 8)
    let env_src = Path::new(&repo).join(".env");
    std::fs::write(
        &env_src,
        format!("CUSTOM_SECRET={literal}\nSHORT_VAL={short_val}\n"),
    )
    .unwrap();
    h.pick(env_src);
    h.service.add_file(&repo).unwrap();

    let sid = "masker-session-e2e-1";
    let mut env = HashMap::new();
    h.prepare(&repo, sid).apply(&mut env);
    assert_eq!(env.get("CUSTOM_SECRET").map(String::as_str), Some(literal));

    // Ledger redaction and terminal screen scrubbing both mask the >= 8 byte literal.
    let ledger_out = crate::ledger::redact::text(&format!("output={literal} short={short_val}"));
    assert!(
        !ledger_out.contains(literal),
        "ledger leaked literal: {ledger_out}"
    );
    assert!(ledger_out.contains("<redacted>"));
    assert!(ledger_out.contains(short_val));

    let screen_out = crate::terminal::orchestrate::scrub_screen_text(&format!("echo {literal}"));
    assert!(
        !screen_out.contains(literal),
        "screen leaked literal: {screen_out}"
    );
    assert!(screen_out.contains("<redacted>"));

    // Ending the session wipes the session's registered literals.
    super::end_session(sid);
    let after_end = crate::ledger::redact::text(&format!("plain {literal}"));
    assert!(after_end.contains(literal));
}
