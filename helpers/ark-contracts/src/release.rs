//! Compiler-checked release manifest, durable phase state machine, signing challenges, and rollback schema.
use crate::kv::json_escape;
use std::collections::BTreeMap;

/// Owner Ed25519 public key (hex) matching `crates/ark-loader/signing-pubkey.txt`.
pub const DEFAULT_SIGNING_PUBKEY_HEX: &str = "b8a1f590202cc78369a8e33567d8833cf53f3534cc045b7f266e6181d2103a96";
pub const PAYLOAD_LOADER_ABI: u32 = 1;
pub const PAYLOAD_MIN_LOADER: u32 = 1;

/// One release version across OpenARK: the app tag `vX.Y.Z`, the site, the GitHub release,
/// and the signed payload manifest `version` are the same number.
/// `code = X*1_000_000 + Y*1_000 + Z`, so minor and patch must stay `< 1000`.
/// Legacy payload codes (`payload-v17` -> 17) decode as `v0.0.17` and sort below every
/// `v0.1.x` code, so the loader's monotonic `highest_version` floor accepts the first
/// tag-encoded payload (`v0.1.1` -> 1001) as an upgrade. TS mirror: `tools/release-version.ts`.
pub fn version_code(tag: &str) -> Result<u64, String> {
    let trimmed = tag.trim();
    let t = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let parts: Vec<&str> = t.split('.').collect();
    if parts.len() != 3 {
        return Err(format!("release tag must be vX.Y.Z (got '{tag}')"));
    }
    let parse = |s: &str| {
        s.parse::<u64>()
            .map_err(|_| format!("release tag component '{s}' is not a non-negative integer"))
    };
    let (x, y, z) = (parse(parts[0])?, parse(parts[1])?, parse(parts[2])?);
    if y >= 1000 || z >= 1000 {
        return Err(format!(
            "release tag minor/patch must be < 1000 for version_code (got '{tag}')"
        ));
    }
    x.checked_mul(1_000_000)
        .and_then(|m| m.checked_add(y * 1_000))
        .and_then(|c| c.checked_add(z))
        .ok_or_else(|| format!("release tag '{tag}' overflows the version code"))
}

/// Splits a version code back into `(major, minor, patch)`; inverse of [`version_code`]
/// for codes >= 1000, and `v0.0.N` for legacy codes `N < 1000`.
pub fn version_decode(code: u64) -> (u64, u64, u64) {
    (code / 1_000_000, (code / 1_000) % 1_000, code % 1_000)
}

/// The user-facing label for a version code, e.g. `1001` -> `"v0.1.1"`.
pub fn version_label(code: u64) -> String {
    let (x, y, z) = version_decode(code);
    format!("v{x}.{y}.{z}")
}

/// Validates a short or full git SHA used as a release folder name (preventing path traversal).
pub fn valid_release_sha(sha: &str) -> bool {
    (4..=40).contains(&sha.len())
        && sha.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-' || b == b'_')
        && !sha.starts_with('-')
}

/// Validates a 64-char lowercase hex SHA-256 string.
pub fn valid_sha256_hex(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Domain-separated canonical payload signing challenge matching `crates/ark-loader/src/verify.rs`
/// and `tools/publish-client-dll.ts`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
pub struct SigningChallenge {
    pub version: u64,
    pub sha256: String,
    pub size: u64,
    pub abi: u32,
    pub min_loader: u32,
    pub built_at: u64,
    pub note: String,
    pub canonical: String,
}

impl SigningChallenge {
    pub fn new(
        version: u64,
        sha256: impl Into<String>,
        size: u64,
        abi: u32,
        min_loader: u32,
        built_at: u64,
        note: impl Into<String>,
    ) -> Result<Self, String> {
        if version == 0 {
            return Err("payload version must be >= 1".into());
        }
        let sha256 = sha256.into().trim().to_ascii_lowercase();
        if !valid_sha256_hex(&sha256) {
            return Err(format!(
                "invalid payload sha256 '{sha256}': expected 64 lowercase hex chars"
            ));
        }
        let clean_note = note.into().replace(['\r', '\n'], " ").trim().to_string();
        let canonical = format!(
            "ark-render-payload-v1\nversion={version}\nsha256={sha256}\nsize={size}\nabi={abi}\nmin_loader={min_loader}\nbuilt_at={built_at}\nnote={clean_note}\n"
        );
        Ok(Self {
            version,
            sha256,
            size,
            abi,
            min_loader,
            built_at,
            note: clean_note,
            canonical,
        })
    }

    /// Formats the signed `payload-v<N>.json` manifest consumed by `ark-loader` and `routes/client.rs`.
    pub fn to_signed_manifest_json(&self, sig_hex: &str) -> String {
        let sig = sig_hex.trim().to_ascii_lowercase();
        format!(
            "{{\n  \"version\": {},\n  \"sha256\": \"{}\",\n  \"size\": {},\n  \"abi\": {},\n  \"min_loader\": {},\n  \"built_at\": {},\n  \"note\": \"{}\",\n  \"sig\": \"{}\",\n  \"url\": \"/api/client/payload/v/{}/dll\"\n}}\n",
            self.version,
            json_escape(&self.sha256),
            self.size,
            self.abi,
            self.min_loader,
            self.built_at,
            json_escape(&self.note),
            json_escape(&sig),
            self.version,
        )
    }
}

/// Pinned immutable description of one atomic cluster release (`/srv/ark/releases/<sha>/manifest.json`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
pub struct ReleaseManifest {
    pub release_sha: String,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub full_sha: String,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub prev_sha: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub subject: String,
    pub created_at: u64,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub panel_sha256: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub arkfix_sha256: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub livemods_sha256: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub offpc_sha256: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub arkswarm_sha256: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub client_version: Option<u64>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub client_sha256: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub client_size: Option<u64>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub client_gzip_size: Option<u64>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub client_manifest_json: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub rollback_client_version: Option<u64>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub rollback_client_manifest_json: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub signing_challenge: Option<SigningChallenge>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub rollback_signing_challenge: Option<SigningChallenge>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub notes: String,
}

impl ReleaseManifest {
    pub fn artifact_hashes(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        if let Some(ref h) = self.panel_sha256 {
            out.insert("panel".into(), h.clone());
        }
        if let Some(ref h) = self.arkfix_sha256 {
            out.insert("arkfix".into(), h.clone());
        }
        if let Some(ref h) = self.livemods_sha256 {
            out.insert("livemods".into(), h.clone());
        }
        if let Some(ref h) = self.offpc_sha256 {
            out.insert("offpc".into(), h.clone());
        }
        if let Some(ref h) = self.arkswarm_sha256 {
            out.insert("arkswarm".into(), h.clone());
        }
        if let Some(ref h) = self.client_sha256 {
            out.insert("client".into(), h.clone());
        }
        out
    }

    pub fn has_server_libs(&self) -> bool {
        self.arkfix_sha256.is_some() || self.livemods_sha256.is_some()
    }
}

/// Durable execution phase of an atomic cluster release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    any(feature = "serde", test),
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum ReleasePhase {
    Prepared,
    Building,
    Staging,
    PromotingCanary,
    PromotingCluster,
    CuttingOver,
    Live,
    Failed,
    RolledBack,
}

impl ReleasePhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Building => "building",
            Self::Staging => "staging",
            Self::PromotingCanary => "promoting_canary",
            Self::PromotingCluster => "promoting_cluster",
            Self::CuttingOver => "cutting_over",
            Self::Live => "live",
            Self::Failed => "failed",
            Self::RolledBack => "rolled_back",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Live | Self::Failed | Self::RolledBack)
    }

    pub const fn can_transition_to(self, next: Self) -> bool {
        use ReleasePhase::*;
        match (self, next) {
            (Prepared, Building | Staging | CuttingOver | Failed | RolledBack) => true,
            (Building, Prepared | Staging | CuttingOver | Failed) => true,
            (Staging, PromotingCanary | CuttingOver | Failed) => true,
            (PromotingCanary, PromotingCluster | CuttingOver | Failed | RolledBack) => true,
            (PromotingCluster, CuttingOver | Failed | RolledBack) => true,
            (CuttingOver, Live | Failed | RolledBack) => true,
            (Live, RolledBack) => true,
            (Failed, RolledBack | Prepared) => true,
            (RolledBack, Prepared) => true,
            _ => false,
        }
    }
}

/// Live durable state tracked in `/srv/ark/releases/<sha>/state.json` and watched via inotify.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
pub struct ReleaseState {
    pub release_sha: String,
    pub phase: ReleasePhase,
    pub started_at_ms: u64,
    pub phase_started_at_ms: u64,
    pub updated_at_ms: u64,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub phase_elapsed_ms: BTreeMap<String, u64>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub artifact_hashes: BTreeMap<String, String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub active_unit: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub error: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub previous_live_sha: Option<String>,
}

impl ReleaseState {
    pub fn new_prepared(
        release_sha: impl Into<String>,
        now_ms: u64,
        artifact_hashes: BTreeMap<String, String>,
        previous_live_sha: Option<String>,
    ) -> Self {
        Self {
            release_sha: release_sha.into(),
            phase: ReleasePhase::Prepared,
            started_at_ms: now_ms,
            phase_started_at_ms: now_ms,
            updated_at_ms: now_ms,
            phase_elapsed_ms: BTreeMap::new(),
            artifact_hashes,
            active_unit: None,
            error: None,
            previous_live_sha,
        }
    }

    pub fn transition_to(&mut self, next: ReleasePhase, now_ms: u64) -> Result<(), String> {
        if self.phase == next {
            self.updated_at_ms = now_ms;
            return Ok(());
        }
        if !self.phase.can_transition_to(next) {
            return Err(format!(
                "invalid release state transition: {} -> {}",
                self.phase.as_str(),
                next.as_str()
            ));
        }
        let elapsed = now_ms.saturating_sub(self.phase_started_at_ms);
        let key = self.phase.as_str().to_string();
        let entry = self.phase_elapsed_ms.entry(key).or_insert(0);
        *entry = entry.saturating_add(elapsed);
        self.phase = next;
        self.phase_started_at_ms = now_ms;
        self.updated_at_ms = now_ms;
        if next != ReleasePhase::Failed {
            self.error = None;
        }
        Ok(())
    }

    pub fn fail(&mut self, err: impl Into<String>, now_ms: u64) {
        let elapsed = now_ms.saturating_sub(self.phase_started_at_ms);
        let key = self.phase.as_str().to_string();
        let entry = self.phase_elapsed_ms.entry(key).or_insert(0);
        *entry = entry.saturating_add(elapsed);
        self.phase = ReleasePhase::Failed;
        self.phase_started_at_ms = now_ms;
        self.updated_at_ms = now_ms;
        self.error = Some(err.into());
    }

    pub fn total_elapsed_ms(&self) -> u64 {
        self.updated_at_ms.saturating_sub(self.started_at_ms)
    }
}

/// Per-map known-good snapshot hashes recorded in `rollback.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
pub struct MapRollbackRef {
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub livemods_hash: String,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub arkfix_hash: String,
}

/// Pre-cutover snapshot enabling 1-command atomic rollback across website, all 6 maps, and clients.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
pub struct ReleaseRollback {
    pub release_sha: String,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub previous_live_sha: Option<String>,
    pub captured_at: u64,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub panel_prev_path: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub panel_prev_sha256: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub map_known_good: BTreeMap<String, MapRollbackRef>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub previous_client_version: Option<u64>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub previous_client_sha256: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub rollback_client_version: Option<u64>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub rollback_client_manifest_json: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub rollback_client_dll_path: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub rollback_client_dll_gz_path: Option<String>,
}

/// Atomic pointer written at `/srv/ark/releases/live.json` after Phase 3c cutover succeeds.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
pub struct LiveReleasePointer {
    pub release_sha: String,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub full_sha: String,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub previous_live_sha: Option<String>,
    pub activated_at: u64,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub panel_sha256: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub arkfix_sha256: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub livemods_sha256: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub client_version: Option<u64>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub client_sha256: Option<String>,
}

/// Structured timing line appended to `/srv/ark/releases/<sha>/timings.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
pub struct ReleaseTimingEvent {
    pub run: String,
    pub stage: String,
    pub ms: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub items: u64,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub detail: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signing_challenge_matches_loader_canonical_format() {
        let sha = "a".repeat(64);
        let ch = SigningChallenge::new(9, &sha, 1_995_500, 1, 1, 1796670000, "v9\nline2").unwrap();
        assert_eq!(
            ch.canonical,
            format!(
                "ark-render-payload-v1\nversion=9\nsha256={sha}\nsize=1995500\nabi=1\nmin_loader=1\nbuilt_at=1796670000\nnote=v9 line2\n"
            )
        );
        let json = ch.to_signed_manifest_json(&"f".repeat(128));
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["version"], 9);
        assert_eq!(parsed["url"], "/api/client/payload/v/9/dll");
        assert_eq!(parsed["note"], "v9 line2");

        assert!(SigningChallenge::new(0, &sha, 10, 1, 1, 1, "x").is_err());
        assert!(SigningChallenge::new(1, "not-a-sha", 10, 1, 1, 1, "x").is_err());
    }

    #[test]
    fn release_manifest_and_state_roundtrip_json_and_transitions() {
        let sha = "deadbeef".to_string();
        let manifest = ReleaseManifest {
            release_sha: sha.clone(),
            full_sha: "deadbeef1234567890".into(),
            prev_sha: Some("cafebabe".into()),
            subject: "atomic ship".into(),
            created_at: 1_796_670_000,
            panel_sha256: Some("1".repeat(64)),
            arkfix_sha256: Some("2".repeat(64)),
            livemods_sha256: Some("3".repeat(64)),
            offpc_sha256: None,
            arkswarm_sha256: None,
            client_version: Some(9),
            client_sha256: Some("4".repeat(64)),
            client_size: Some(2_000_000),
            client_gzip_size: Some(835_000),
            client_manifest_json: Some("{\"version\":9}".into()),
            rollback_client_version: Some(10),
            rollback_client_manifest_json: Some("{\"version\":10}".into()),
            signing_challenge: None,
            rollback_signing_challenge: None,
            notes: "test release".into(),
        };
        let raw = serde_json::to_string_pretty(&manifest).unwrap();
        let back: ReleaseManifest = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, manifest);
        assert_eq!(back.artifact_hashes().len(), 4);

        let mut st = ReleaseState::new_prepared(&sha, 1_000, manifest.artifact_hashes(), manifest.prev_sha.clone());
        assert_eq!(st.phase, ReleasePhase::Prepared);
        assert!(!st.phase.is_terminal());

        // Illegal skip: Prepared -> Live must fail.
        assert!(st.transition_to(ReleasePhase::Live, 1_100).is_err());

        // Valid happy path: Prepared -> Building -> Staging -> PromotingCanary -> PromotingCluster -> CuttingOver -> Live
        st.transition_to(ReleasePhase::Building, 1_500).unwrap();
        st.transition_to(ReleasePhase::Staging, 6_500).unwrap();
        st.transition_to(ReleasePhase::PromotingCanary, 8_200).unwrap();
        st.transition_to(ReleasePhase::PromotingCluster, 11_700).unwrap();
        st.transition_to(ReleasePhase::CuttingOver, 13_000).unwrap();
        st.transition_to(ReleasePhase::Live, 13_600).unwrap();

        assert!(st.phase.is_terminal());
        assert_eq!(st.phase_elapsed_ms.get("prepared"), Some(&500));
        assert_eq!(st.phase_elapsed_ms.get("building"), Some(&5_000));
        assert_eq!(st.phase_elapsed_ms.get("staging"), Some(&1_700));
        assert_eq!(st.phase_elapsed_ms.get("promoting_canary"), Some(&3_500));
        assert_eq!(st.phase_elapsed_ms.get("promoting_cluster"), Some(&1_300));
        assert_eq!(st.phase_elapsed_ms.get("cutting_over"), Some(&600));
        assert_eq!(st.total_elapsed_ms(), 12_600);

        let st_json = serde_json::to_string(&st).unwrap();
        let st_back: ReleaseState = serde_json::from_str(&st_json).unwrap();
        assert_eq!(st_back, st);

        // Live -> RolledBack is valid; RolledBack -> Live is rejected.
        st.transition_to(ReleasePhase::RolledBack, 16_000).unwrap();
        assert!(st.transition_to(ReleasePhase::Live, 17_000).is_err());
    }

    #[test]
    fn version_code_label_decode_agree_with_ts_mirror() {
        // Same vectors as tools/release-version.test.ts; keep both in step.
        assert_eq!(version_code("v0.1.1").unwrap(), 1001);
        assert_eq!(version_code("v0.1.0").unwrap(), 1000);
        assert_eq!(version_code("v1.0.0").unwrap(), 1_000_000);
        assert_eq!(version_code("1.2.3").unwrap(), 1_002_003);
        assert_eq!(version_label(1001), "v0.1.1");
        assert_eq!(version_label(1_002_003), "v1.2.3");
        assert_eq!(version_decode(1_002_003), (1, 2, 3));
        // Legacy payload-v17 sorts below the first tag-encoded release: upgrade, not downgrade.
        assert_eq!(version_label(17), "v0.0.17");
        assert!(version_code("v0.1.1").unwrap() > 17);
        for bad in ["1001", "v1.2", "v0.1000.0", "v0.1.1000", "v1.2.3-beta", ""] {
            assert!(version_code(bad).is_err(), "expected Err for {bad:?}");
        }
    }

    #[test]
    fn valid_release_sha_rejects_traversal_and_flags() {
        assert!(valid_release_sha("980f8d9"));
        assert!(valid_release_sha("27d2635abcdef1234"));
        assert!(!valid_release_sha("../evil"));
        assert!(!valid_release_sha("--flag"));
        assert!(!valid_release_sha("ab"));
        assert!(!valid_release_sha("a/b"));
    }
}
