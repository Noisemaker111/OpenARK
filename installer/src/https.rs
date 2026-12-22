//! The one HTTPS setup for every request the app makes. ureq's own default asks
//! for a TLS library the exe leaves out and panics on the first https address,
//! so start every request here.

use std::time::Duration;

use ureq::config::ConfigBuilder;
use ureq::typestate::AgentScope;

pub(crate) fn config(timeout: Duration) -> ConfigBuilder<AgentScope> {
    ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .timeout_global(Some(timeout))
}

/// HTTPS only.
pub(crate) fn agent(timeout: Duration) -> ureq::Agent {
    config(timeout).https_only(true).build().into()
}

#[cfg(test)]
mod tests {
    #[test]
    fn requests_use_the_tls_the_exe_ships_with() {
        let agent = super::agent(std::time::Duration::from_secs(1));
        assert!(matches!(agent.config().tls_config().provider(), ureq::tls::TlsProvider::NativeTls));
    }
}
