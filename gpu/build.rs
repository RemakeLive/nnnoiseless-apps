use nnnoiseless as _; // Fetch the private kernel sources through Cargo.
use std::{env, fs, path::Path, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=Cargo.lock");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let output = Command::new(env::var_os("CARGO").unwrap())
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--format-version",
            "1",
            "--filter-platform",
        ])
        .arg(env::var("HOST").unwrap())
        .output()
        .expect("read Cargo dependency metadata");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let core = metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pkg| pkg["name"] == "nnnoiseless")
        .expect("missing pinned crate");
    let src = Path::new(core["manifest_path"].as_str().unwrap())
        .parent()
        .unwrap()
        .join("src");
    println!("cargo:rustc-env=CORE_SRC={}", src.display());
    let modules = format!(
        "#[allow(dead_code)] #[path = {:?}] mod simd;\n#[allow(dead_code)] #[path = {:?}] pub(crate) mod util;",
        src.join("simd.rs"), src.join("util.rs")
    );
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("cpu_modules.rs"),
        modules,
    )
    .unwrap();
}
