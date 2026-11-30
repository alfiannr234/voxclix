use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/voxclix.rc");
    println!("cargo:rerun-if-changed=assets/voxclix.ico");
    println!("cargo:rerun-if-changed=assets/voxclix.manifest");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let assets_dir = manifest_dir.join("assets");
    let rc_file = assets_dir.join("voxclix.rc");

    if !rc_file.is_file() {
        panic!("Missing Windows resource script: {}", rc_file.display());
    }

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "x86_64".into());

    if target_env == "gnu" {
        let out_obj = out_dir.join("voxclix_res.o");
        compile_with_windres(&rc_file, &assets_dir, &out_obj, &target_arch);
        println!("cargo:rustc-link-arg-bin=voxclix={}", out_obj.display());
    } else {
        let out_res = out_dir.join("voxclix.res");
        compile_with_rc(&rc_file, &assets_dir, &out_res);
        println!("cargo:rustc-link-arg-bin=voxclix={}", out_res.display());
    }
}

fn compile_with_windres(rc_file: &Path, assets_dir: &Path, out_obj: &Path, target_arch: &str) {
    let format = match target_arch {
        "x86" => "pe-i386",
        _ => "pe-x86-64",
    };

    let candidates = ["windres", "x86_64-w64-mingw32-windres", "llvm-windres"];
    for tool in candidates {
        let status = Command::new(tool)
            .current_dir(assets_dir)
            .arg("-F")
            .arg(format)
            .arg("-O")
            .arg("coff")
            .arg("-I")
            .arg(".")
            .arg(rc_file.file_name().expect("rc file name"))
            .arg("-o")
            .arg(out_obj)
            .status();

        if let Ok(st) = status {
            if st.success() {
                return;
            }
            panic!(
                "Windows resource compiler `{tool}` failed with exit status {st} for {}",
                rc_file.display()
            );
        }
    }

    panic!("Could not find windres / x86_64-w64-mingw32-windres / llvm-windres on PATH to compile assets/voxclix.rc");
}

fn compile_with_rc(rc_file: &Path, assets_dir: &Path, out_res: &Path) {
    let candidates = ["rc.exe", "llvm-rc"];
    for tool in candidates {
        let status = Command::new(tool)
            .current_dir(assets_dir)
            .arg("/nologo")
            .arg("/I")
            .arg(".")
            .arg("/fo")
            .arg(out_res)
            .arg(rc_file.file_name().expect("rc file name"))
            .status();

        if let Ok(st) = status {
            if st.success() {
                return;
            }
            panic!(
                "Windows resource compiler `{tool}` failed with exit status {st} for {}",
                rc_file.display()
            );
        }
    }

    panic!("Could not find rc.exe or llvm-rc on PATH to compile assets/voxclix.rc");
}
