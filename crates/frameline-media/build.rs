use std::{env, path::PathBuf, process::Command};

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{cmd:?} failed");
    String::from_utf8(out.stdout).unwrap()
}

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=AR");
    let cc = env::var_os("CC").unwrap_or_else(|| "cc".into());
    let ar = env::var_os("AR").unwrap_or_else(|| "ar".into());
    let mut packages = vec!["libavcodec", "libavutil", "libva", "libva-drm"];
    let mut sources = vec!["decode_va"];
    println!("cargo:rustc-check-cfg=cfg(has_vulkan)");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=CPATH");
    // Some distributions package the loader separately from the SDK headers.
    let vulkan = Command::new("pkg-config")
        .args(["--cflags", "vulkan"])
        .output()
        .unwrap();
    let mut bundled = false;
    if vulkan.status.success() {
        let headers = Command::new(&cc)
            .args(String::from_utf8_lossy(&vulkan.stdout).split_whitespace())
            .args(["-E", "-dM", "-x", "c", "-include", "vulkan/vulkan.h", "-"])
            .output()
            .unwrap();
        let macros = String::from_utf8_lossy(&headers.stdout);
        bundled = !headers.status.success()
            || !macros.contains("#define VK_API_VERSION_1_2 ")
            || !macros.contains("#define VK_EXT_physical_device_drm ");
        if bundled {
            for header in ["vulkan.h", "vulkan_core.h", "vk_platform.h"] {
                println!("cargo:rerun-if-changed=ffi/include/vulkan/{header}");
            }
        }
        let shader = "../../shaders/grade.comp";
        println!("cargo:rerun-if-changed={shader}");
        println!("cargo:rerun-if-env-changed=PATH");
        // Use the StorageBuffer storage class so only storageBuffer8BitAccess
        // is needed for byte loads and stores.
        let shader_status = Command::new("glslc")
            .args([
                "-O",
                "--target-env=vulkan1.2",
                "-fshader-stage=compute",
                shader,
                "-o",
            ])
            .arg(out.join("grade.spv"))
            .status();
        match shader_status {
            Ok(status) if status.success() => {
                packages.push("vulkan");
                sources.push("vk_grade");
                println!("cargo:rustc-cfg=has_vulkan");
            }
            Ok(status) => {
                println!("cargo:warning=glslc failed ({status}), building CPU grader only")
            }
            Err(err) => {
                println!("cargo:warning=glslc unavailable ({err}), building CPU grader only")
            }
        }
    } else {
        println!("cargo:warning=Vulkan loader unavailable, building CPU grader only");
    }
    let flags = run(Command::new("pkg-config").arg("--cflags").args(&packages));
    let mut archive = Command::new(ar);
    archive.arg("crs").arg(out.join("libframeline_media_ffi.a"));
    for name in sources {
        let src = format!("ffi/{name}.c");
        let obj = out.join(format!("{name}.o"));
        println!("cargo:rerun-if-changed={src}");
        let mut compiler = Command::new(&cc);
        if bundled && name == "vk_grade" {
            compiler.arg("-Iffi/include");
        }
        run(compiler
            .args(["-std=c11", "-O2", "-fPIC", "-Wall", "-Wextra"])
            .args(flags.split_whitespace())
            .args(["-c", &src, "-o"])
            .arg(&obj));
        archive.arg(obj);
    }
    run(&mut archive);
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=frameline_media_ffi");
    let libs = run(Command::new("pkg-config").arg("--libs").args(&packages));
    for flag in libs.split_whitespace() {
        if let Some(lib) = flag.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={lib}");
        } else if let Some(dir) = flag.strip_prefix("-L") {
            println!("cargo:rustc-link-search=native={dir}");
        }
    }
}
