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

fn tool(var: &str, fallback: &str) -> (String, Vec<String>) {
    let value = env::var(var)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| fallback.to_owned());
    let mut parts = value.split_whitespace();
    let program = parts.next().unwrap_or(fallback).to_owned();
    (program, parts.map(str::to_owned).collect())
}

fn main() {
    println!("cargo:rerun-if-changed=ffi/pw_shim.c");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=AR");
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
    let (cc, cc_args) = tool("CC", "cc");
    let status = Command::new(&cc)
        .args(cc_args)
        .args(["-std=gnu11", "-Wall", "-Wextra", "-fPIC", "-pthread", "-O2"])
        .args(pkg_config("--cflags").split_whitespace())
        .args(["-c", "ffi/pw_shim.c", "-o"])
        .arg(&object)
        .status()
        .unwrap_or_else(|err| panic!("run {cc}: {err}"));
    assert!(status.success(), "failed to compile PipeWire shim");
    let (ar, ar_args) = tool("AR", "ar");
    let status = Command::new(&ar)
        .args(ar_args)
        .arg("crs")
        .arg(out.join("libframeline_pw.a"))
        .arg(object)
        .status()
        .unwrap_or_else(|err| panic!("run {ar}: {err}"));
    assert!(status.success(), "failed to archive PipeWire shim");
}
