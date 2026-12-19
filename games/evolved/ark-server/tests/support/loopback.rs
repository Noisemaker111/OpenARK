use ark_server::{BootedServer, LaunchConfig, RunSummary, net_bridge::BoundAddresses};
use std::thread::JoinHandle;

/// Let the OS reserve each ephemeral port on the actual server socket.
/// A probe socket released before boot races every other concurrent suite.
pub fn spawn(cfg: LaunchConfig) -> (JoinHandle<Result<RunSummary, String>>, BoundAddresses) {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let server = std::thread::spawn(move || {
        let booted = BootedServer::boot(cfg)?;
        let bound = booted.network.as_ref().ok_or("missing network")?.bound;
        tx.send(bound).map_err(|_| "test receiver closed")?;
        booted.run(None)
    });
    let Ok(bound) = rx.recv_timeout(std::time::Duration::from_secs(10)) else {
        if server.is_finished() {
            panic!("test server exited during startup: {:?}", server.join().unwrap().err());
        }
        panic!("no bound addresses from test server");
    };
    (server, bound)
}
