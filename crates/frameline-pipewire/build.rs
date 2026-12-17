use std::{env, path::PathBuf, process::Command};

fn pkg_config(option: &str) -> String {
    let flags = Command::new("pkg-config")
        .args([option, "libpipewire-0.3"])
        .output()
        .expect("run pkg-config");
    assert!(
        flags.status.success(),
        "{}",
        String::from_utf8_lossy(&flags.stderr)
    );

    String::from_utf8(flags.stdout).unwrap()
}

fn main() {
    println!("cargo:rerun-if-changed=ffi/pw_shim.c");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let object = out.join("pw_shim.o");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=frameline_pw");
    for flag in pkg_config("--libs").split_whitespace() {
        if let Some(lib) = flag.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={lib}");
        } else if let Some(path) = flag.strip_prefix("-L") {
            println!("cargo:rustc-link-search=native={path}");
        } else {
            println!("cargo:rustc-link-arg={flag}");
        }
    }
    let status = Command::new("gcc")
        .args(["-std=gnu11", "-Wall", "-Wextra", "-fPIC", "-pthread", "-O2"])
        .args(pkg_config("--cflags").split_whitespace())
        .args(["-c", "ffi/pw_shim.c", "-o"])
        .arg(&object)
        .status()
        .expect("run gcc");
    assert!(status.success(), "failed to compile PipeWire shim");
    let status = Command::new("ar")
        .arg("crs")
        .arg(out.join("libframeline_pw.a"))
        .arg(object)
        .status()
        .expect("run ar");
    assert!(status.success(), "failed to archive PipeWire shim");
}
