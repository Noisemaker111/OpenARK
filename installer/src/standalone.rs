use std::fs;
use std::io;

// Keep the extracted files alive for the entire GUI or CLI invocation.
pub fn extract() -> io::Result<tempfile::TempDir> {
    let root = tempfile::tempdir()?;
    let ase = root.path().join("ase");
    let signed = ase.join("ark-payload");
    fs::create_dir_all(&signed)?;
    macro_rules! bundled {
        ($name:expr) => {
            include_bytes!(concat!(env!("OPENARK_BUNDLE"), "/", $name))
        };
    }
    fs::write(ase.join("d3d11.dll"), bundled!("d3d11.dll"))?;
    fs::write(ase.join("ark_symbols.bin"), bundled!("ark_symbols.bin"))?;
    macro_rules! payload {
        ($ext:literal) => {{
            const NAME: &str = concat!("payload-v", env!("OPENARK_VERSION"), $ext);
            fs::write(signed.join(NAME), bundled!(concat!("payload-v", env!("OPENARK_VERSION"), $ext)))?;
        }};
    }
    payload!(".dll");
    payload!(".manifest.json");
    Ok(root)
}
