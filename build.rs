use flate2::{Compression, write::GzEncoder};
use sha2::{Digest, Sha256};
use std::{env, fs, io, io::Write, path::PathBuf};

fn main() -> io::Result<()> {
    let path = "web/generated/relay-moq.js";
    println!("cargo:rerun-if-changed={path}");
    let module = fs::read(path)?;
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let mut gzip = GzEncoder::new(
        fs::File::create(out.join("relay-moq.js.gz"))?,
        Compression::best(),
    );
    gzip.write_all(&module)?;
    gzip.finish()?;
    println!(
        "cargo:rustc-env=RELAY_MOQ_ETAG=W/\"{:x}\"",
        Sha256::digest(&module)
    );

    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_VOICE_WORKERS");
    if env::var_os("CARGO_FEATURE_VOICE_WORKERS").is_none() {
        return Ok(());
    }

    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => {
            println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN");
            println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/../lib/camera-hub-voice");
        }
        Ok("macos") => {
            println!("cargo:rustc-link-arg=-Wl,-rpath,@loader_path");
            println!("cargo:rustc-link-arg=-Wl,-rpath,@loader_path/../lib/camera-hub-voice");
        }
        _ => {}
    }
    Ok(())
}
