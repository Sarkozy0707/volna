use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=installer/volna.manifest");
    println!("cargo:rerun-if-changed=assets/volna.ico");
    println!("cargo:rerun-if-env-changed=VOLNA_SETUP_PAYLOAD_RS");
    println!("cargo:rerun-if-env-changed=VOLNA_WINDRES");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let payload = if let Some(path) = env::var_os("VOLNA_SETUP_PAYLOAD_RS") {
        println!("cargo:rerun-if-changed={}", PathBuf::from(&path).display());
        fs::read_to_string(path).expect("read packaging-generated immutable payload")
    } else {
        // Tests/checks can compile without a release payload. Installation rejects it.
        "pub static PAYLOAD: &[PayloadFile] = &[];\npub const PAYLOAD_ID: &str = \"unpackaged\";\n".to_owned()
    };
    fs::write(out.join("setup_payload.rs"), payload).expect("write payload include");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") { return; }
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let manifest = root.join("installer/volna.manifest");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        for bin in ["volna", "volna-setup"] {
            println!("cargo:rustc-link-arg-bin={bin}=/MANIFEST:EMBED");
            println!("cargo:rustc-link-arg-bin={bin}=/MANIFESTINPUT:{}", manifest.display());
        }
    } else {
        // Keep resource input/output on the ASCII build path: GNU tools may not
        // accept a Unicode source path. No downloaded resource compiler is run.
        fs::copy(&manifest, out.join("volna.manifest")).expect("stage manifest");
        fs::copy(root.join("assets/volna.ico"), out.join("volna.ico")).expect("stage icon");
        fs::write(out.join("volna.rc"), "1 24 \"volna.manifest\"\n1 ICON \"volna.ico\"\n").expect("resource source");
        let compiler = env::var_os("VOLNA_WINDRES").unwrap_or_else(|| "windres.exe".into());
        let status = Command::new(compiler).current_dir(&out)
            .args(["-i", "volna.rc", "-o", "volna-resource.o", "-O", "coff"])
            .status().expect("trusted GNU windres (set VOLNA_WINDRES)");
        assert!(status.success(), "resource compiler failed");
        for bin in ["volna", "volna-setup"] {
            println!("cargo:rustc-link-arg-bin={bin}={}", out.join("volna-resource.o").display());
        }
    }
}
