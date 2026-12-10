// manager.rs — Deterministic atomic shadow-copy swap manager (`HotReloadManager`) with fail-closed verification and automatic rollback.

use std::ffi::c_void;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::abi::{HostContext, ARK_HOTRELOAD_ABI_VERSION};
use crate::platform::{BackendError, NativeBackend, PayloadBackend};
use crate::shadow::{cleanup_stale_shadows, default_lib_ext, write_atomic_shadow, CleanupReport};
use crate::state::{c_state_get, c_state_remove, c_state_set, StateBag};
use crate::verify::{VerifyError, VerifyPolicy};

/// Configuration for [`HotReloadManager`].
#[derive(Debug, Clone)]
pub struct HotReloadConfig {
    /// Source DLL / `.so` path updated on disk by deployment or `ark-modsync`.
    pub source_path: PathBuf,
    /// Directory where `<payload_name>.active.<pid>.<gen>.<ext>` shadow copies are stored.
    pub shadow_dir: PathBuf,
    /// Logical stem used for shadow filenames (e.g. `"ark_payload"`).
    pub payload_name: String,
    /// Shared library extension without leading dot (`"dll"`, `"so"`, `"dylib"`).
    pub lib_ext: String,
    /// Fail-closed SHA-256 and/or Ed25519 verification policy.
    pub policy: VerifyPolicy,
    /// Optional explicit signature sidecar file (defaults to `<source_path>.sig` if public key is set).
    pub sig_path: Option<PathBuf>,
    /// Optional `.reload` trigger file checked by [`HotReloadManager::reload_if_changed`] and watcher.
    pub trigger_path: Option<PathBuf>,
    /// Background polling cadence (default: 500 ms).
    pub poll_interval: Duration,
    /// Optional opaque host pointer forwarded into [`HostContext::user_data`].
    pub user_data: usize,
}

impl HotReloadConfig {
    pub fn new(source_path: impl Into<PathBuf>, payload_name: impl Into<String>) -> Self {
        let source_path = source_path.into();
        let shadow_dir = source_path
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let lib_ext = source_path
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
            .map(|e| e.to_string())
            .unwrap_or_else(|| default_lib_ext().to_string());
        Self {
            source_path,
            shadow_dir,
            payload_name: payload_name.into(),
            lib_ext,
            policy: VerifyPolicy::default(),
            sig_path: None,
            trigger_path: None,
            poll_interval: Duration::from_millis(500),
            user_data: 0,
        }
    }

    pub fn resolved_sig_path(&self) -> PathBuf {
        if let Some(p) = &self.sig_path {
            return p.clone();
        }
        let mut os = self.source_path.as_os_str().to_os_string();
        os.push(".sig");
        PathBuf::from(os)
    }
}

/// Outcome of a successful load or swap check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadOutcome {
    Unchanged,
    LoadedInitial {
        generation: u64,
        sha256: String,
        shadow_path: PathBuf,
    },
    Swapped {
        from_generation: u64,
        to_generation: u64,
        sha256: String,
        shadow_path: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadError {
    SourceIo(String),
    Verify(VerifyError),
    ShadowIo(String),
    Backend(BackendError),
    /// Candidate failed load/attach, and the manager automatically rolled back to `restored_generation`.
    RolledBack {
        failed_generation: u64,
        restored_generation: u64,
        cause: BackendError,
    },
    /// Candidate failed AND rollback of last-known-good also failed (fatal).
    RollbackFailed {
        failed_generation: u64,
        cause: BackendError,
        rollback_cause: BackendError,
    },
}

impl fmt::Display for ReloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReloadError::SourceIo(e) => write!(f, "failed reading payload source: {e}"),
            ReloadError::Verify(e) => write!(f, "payload verification rejected: {e}"),
            ReloadError::ShadowIo(e) => write!(f, "failed writing shadow copy: {e}"),
            ReloadError::Backend(e) => write!(f, "payload backend error: {e}"),
            ReloadError::RolledBack {
                failed_generation,
                restored_generation,
                cause,
            } => write!(
                f,
                "candidate gen {failed_generation} failed ({cause}); automatically rolled back to gen {restored_generation}"
            ),
            ReloadError::RollbackFailed {
                failed_generation,
                cause,
                rollback_cause,
            } => write!(
                f,
                "candidate gen {failed_generation} failed ({cause}) AND rollback failed ({rollback_cause})"
            ),
        }
    }
}

impl std::error::Error for ReloadError {}

struct ActivePayload<H> {
    generation: u64,
    sha256: String,
    shadow_path: PathBuf,
    handle: H,
}

/// Deterministic, atomic shadow-copy hot-reload manager.
pub struct HotReloadManager<B: PayloadBackend = NativeBackend> {
    config: HotReloadConfig,
    backend: B,
    pid: u32,
    next_generation: u64,
    state: Arc<StateBag>,
    active: Option<ActivePayload<B::Handle>>,
    last_trigger_mtime: Option<SystemTime>,
}

impl HotReloadManager<NativeBackend> {
    pub fn new(config: HotReloadConfig) -> Self {
        Self::with_backend(config, NativeBackend)
    }
}

impl<B: PayloadBackend> HotReloadManager<B> {
    pub fn with_backend(config: HotReloadConfig, backend: B) -> Self {
        Self {
            config,
            backend,
            pid: std::process::id(),
            next_generation: 1,
            state: Arc::new(StateBag::new()),
            active: None,
            last_trigger_mtime: None,
        }
    }

    pub fn config(&self) -> &HotReloadConfig {
        &self.config
    }

    pub fn state(&self) -> Arc<StateBag> {
        Arc::clone(&self.state)
    }

    pub fn active_generation(&self) -> Option<u64> {
        self.active.as_ref().map(|a| a.generation)
    }

    pub fn active_sha256(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.sha256.as_str())
    }

    pub fn active_shadow_path(&self) -> Option<&Path> {
        self.active.as_ref().map(|a| a.shadow_path.as_path())
    }

    pub fn set_expected_sha256(&mut self, expected: Option<String>) {
        self.config.policy.expected_sha256 = expected;
    }

    /// Removes stale `<name>.active.<pid>.<gen>.<ext>` files while keeping the active shadow copy.
    pub fn cleanup_stale_shadows(&self) -> std::io::Result<CleanupReport> {
        let keep: Vec<&Path> = self
            .active
            .as_ref()
            .map(|a| vec![a.shadow_path.as_path()])
            .unwrap_or_default();
        cleanup_stale_shadows(
            &self.config.shadow_dir,
            &self.config.payload_name,
            &self.config.lib_ext,
            &keep,
        )
    }

    /// Loads the initial payload from `config.source_path`, verifying SHA-256 + Ed25519 first.
    pub fn load_initial(&mut self) -> Result<ReloadOutcome, ReloadError> {
        if self.active.is_some() {
            return self.reload();
        }

        let _ = self.cleanup_stale_shadows();

        let (verified_bytes, sha256) = self.read_and_verify_source()?;
        let gen = self.alloc_generation();
        let shadow_path = write_atomic_shadow(
            &self.config.shadow_dir,
            &self.config.payload_name,
            self.pid,
            gen,
            &self.config.lib_ext,
            &verified_bytes,
        )
        .map_err(|e| ReloadError::ShadowIo(e.to_string()))?;

        let ctx = self.build_host_context(gen, &sha256);
        let mut handle = match self.backend.load(&shadow_path) {
            Ok(h) => h,
            Err(e) => {
                let _ = fs::remove_file(&shadow_path);
                return Err(ReloadError::Backend(e));
            }
        };

        if let Err(e) = self.backend.attach(&mut handle, &ctx) {
            let _ = self.backend.unload(handle);
            let _ = fs::remove_file(&shadow_path);
            return Err(ReloadError::Backend(e));
        }

        self.refresh_trigger_mtime();
        self.active = Some(ActivePayload {
            generation: gen,
            sha256: sha256.clone(),
            shadow_path: shadow_path.clone(),
            handle,
        });

        Ok(ReloadOutcome::LoadedInitial {
            generation: gen,
            sha256,
            shadow_path,
        })
    }

    /// Checks whether `source_path` has a new SHA-256 OR `trigger_path` was touched since last load;
    /// if so, performs an atomic hot-swap.
    pub fn reload_if_changed(&mut self) -> Result<ReloadOutcome, ReloadError> {
        if self.active.is_none() {
            return self.load_initial();
        }

        let trigger_fired = self.check_trigger_fired();
        let current_bytes =
            fs::read(&self.config.source_path).map_err(|e| ReloadError::SourceIo(e.to_string()))?;
        let candidate_sha = crate::verify::sha256_hex(&current_bytes);

        let same_hash = self
            .active
            .as_ref()
            .map(|a| a.sha256 == candidate_sha)
            .unwrap_or(false);

        if same_hash && !trigger_fired {
            return Ok(ReloadOutcome::Unchanged);
        }

        self.reload()
    }

    /// Atomically verifies, shadow-copies, and swaps in the payload at `config.source_path`.
    ///
    /// - Fails closed **before** detaching the current payload if SHA-256 or Ed25519 verification fails.
    /// - Automatically rolls back to the last-known-good shadow copy if the candidate fails load or `attach`.
    pub fn reload(&mut self) -> Result<ReloadOutcome, ReloadError> {
        if self.active.is_none() {
            return self.load_initial();
        }

        // 1. Verify candidate BEFORE detaching active payload (fail-closed!).
        let (verified_bytes, new_sha) = self.read_and_verify_source()?;
        let new_gen = self.alloc_generation();
        let new_shadow = write_atomic_shadow(
            &self.config.shadow_dir,
            &self.config.payload_name,
            self.pid,
            new_gen,
            &self.config.lib_ext,
            &verified_bytes,
        )
        .map_err(|e| ReloadError::ShadowIo(e.to_string()))?;

        // 2. Detach & unload active payload, preserving its shadow file for automatic rollback.
        let mut prev = self.active.take().expect("checked active.is_some()");
        let prev_ctx = self.build_host_context(prev.generation, &prev.sha256);
        let _ = self.backend.detach(&mut prev.handle, &prev_ctx);
        let _ = self.backend.unload(prev.handle);

        // 3. Load & attach candidate shadow.
        let new_ctx = self.build_host_context(new_gen, &new_sha);
        let candidate_result = self.backend.load(&new_shadow).and_then(|mut h| {
            if let Err(attach_err) = self.backend.attach(&mut h, &new_ctx) {
                let _ = self.backend.unload(h);
                Err(attach_err)
            } else {
                Ok(h)
            }
        });

        match candidate_result {
            Ok(new_handle) => {
                // Swap succeeded: delete previous shadow copy (best-effort) and record new active state.
                let _ = fs::remove_file(&prev.shadow_path);
                self.refresh_trigger_mtime();
                self.active = Some(ActivePayload {
                    generation: new_gen,
                    sha256: new_sha.clone(),
                    shadow_path: new_shadow.clone(),
                    handle: new_handle,
                });
                Ok(ReloadOutcome::Swapped {
                    from_generation: prev.generation,
                    to_generation: new_gen,
                    sha256: new_sha,
                    shadow_path: new_shadow,
                })
            }
            Err(cause) => {
                // Candidate failed: remove broken shadow and roll back immediately to last-known-good!
                let _ = fs::remove_file(&new_shadow);
                let restore_ctx = self.build_host_context(prev.generation, &prev.sha256);
                let restored = self.backend.load(&prev.shadow_path).and_then(|mut h| {
                    if let Err(e) = self.backend.attach(&mut h, &restore_ctx) {
                        let _ = self.backend.unload(h);
                        Err(e)
                    } else {
                        Ok(h)
                    }
                });
                match restored {
                    Ok(restored_handle) => {
                        self.refresh_trigger_mtime();
                        self.active = Some(ActivePayload {
                            generation: prev.generation,
                            sha256: prev.sha256,
                            shadow_path: prev.shadow_path,
                            handle: restored_handle,
                        });
                        Err(ReloadError::RolledBack {
                            failed_generation: new_gen,
                            restored_generation: prev.generation,
                            cause,
                        })
                    }
                    Err(rollback_cause) => Err(ReloadError::RollbackFailed {
                        failed_generation: new_gen,
                        cause,
                        rollback_cause,
                    }),
                }
            }
        }
    }

    /// Cleanly detaches, unloads, and removes the active shadow copy.
    pub fn shutdown(&mut self) {
        if let Some(mut active) = self.active.take() {
            let ctx = self.build_host_context(active.generation, &active.sha256);
            let _ = self.backend.detach(&mut active.handle, &ctx);
            let _ = self.backend.unload(active.handle);
            let _ = fs::remove_file(&active.shadow_path);
        }
    }

    fn alloc_generation(&mut self) -> u64 {
        let g = self.next_generation;
        self.next_generation += 1;
        g
    }

    fn read_and_verify_source(&self) -> Result<(Vec<u8>, String), ReloadError> {
        let bytes =
            fs::read(&self.config.source_path).map_err(|e| ReloadError::SourceIo(e.to_string()))?;
        let sig_bytes = if self.config.policy.ed25519_public_key.is_some() {
            let sig_path = self.config.resolved_sig_path();
            fs::read(&sig_path).ok()
        } else {
            None
        };
        let sha256 = self
            .config
            .policy
            .verify_bytes(&bytes, sig_bytes.as_deref())
            .map_err(ReloadError::Verify)?;
        Ok((bytes, sha256))
    }

    fn build_host_context(&self, generation: u64, sha256: &str) -> HostContext {
        let mut sha_buf = [0u8; 65];
        let src = sha256.as_bytes();
        let n = src.len().min(64);
        sha_buf[..n].copy_from_slice(&src[..n]);
        sha_buf[n] = 0;

        HostContext {
            abi_version: ARK_HOTRELOAD_ABI_VERSION,
            _reserved: 0,
            generation,
            payload_sha256: sha_buf,
            user_data: self.config.user_data as *mut c_void,
            state_bag: Arc::as_ptr(&self.state) as *mut c_void,
            state_get: Some(c_state_get),
            state_set: Some(c_state_set),
            state_remove: Some(c_state_remove),
        }
    }

    fn current_trigger_mtime(&self) -> Option<SystemTime> {
        let p = self.config.trigger_path.as_ref()?;
        fs::metadata(p).ok()?.modified().ok()
    }

    fn refresh_trigger_mtime(&mut self) {
        self.last_trigger_mtime = self.current_trigger_mtime();
    }

    fn check_trigger_fired(&self) -> bool {
        match (self.last_trigger_mtime, self.current_trigger_mtime()) {
            (None, Some(_)) => true,
            (Some(prev), Some(curr)) => curr > prev,
            _ => false,
        }
    }
}

impl<B: PayloadBackend> Drop for HotReloadManager<B> {
    fn drop(&mut self) {
        self.shutdown();
    }
}
